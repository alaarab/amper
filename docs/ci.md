# CI

GitHub Actions checks every PR and every push to `engine` on Ubuntu with the repository
toolchain. Mesa supplies software Vulkan. Two more jobs lint the phone code,
see [Phones](#phones). The heavy pipeline covers pinned
rendering checks, the full gate, Windows hardware, a macOS client build, browser backends, FXC
and a downstream build. It is not connected at present, so the lead runs its full gate by hand
before a tag. See [Tag by hand](releases.md#tag-by-hand) and [Heavy CI setup](releases.md#heavy-ci-setup).
The following sections also document standalone diagnostics.

Actions also runs the `amper_core` tests as a release `wasm32-wasip1` module in Node with `.cargo/simd.toml`, the
instruction set of the WebGPU browser build. `crates/amper_core/tests/simd_parity.rs` pins loops the compiler
vectorises to the bits of the native build. The WebGL2 browser build has no SIMD, so browsers without it can still play.

Steps of their own lint what the workspace lint leaves out: the browser code of `amper_client` for WebGPU and for
WebGL2, `capture` and `agent` of `amper_client`, and `golden` of `amper_tools`. They only compile. The golden tests
themselves run in the heavy pipeline.

## Phones

The Linux jobs never compile the code behind `target_os = "android"` or `"ios"`. Two GitHub Actions jobs run Clippy on
`amper_client` and the engine crates it uses, with warnings as errors:

| Job | Target | Runner | Also linted |
| --- | --- | --- | --- |
| `android` | `aarch64-linux-android`, API 26 | Ubuntu, its own NDK | `hello_window_android` |
| `ios` | `aarch64-apple-ios` | Ubuntu, lint only | `hello_window`, `touch_controls`, `sign_in` |

Both jobs lint the client with `net` and `intro`. Android also links the starter library with
those features using the NDK. Neither job launches an app or checks device behavior.

## Starter projects

`scripts/integration-gate --full` creates the third-person starter with `amper new`, compiles it and steps it without
a window (`scripts/gate-starter.sh`). The workspace tests create every template and check its files, but never compile
one, and nothing builds the other five. Before a release, and after a change to `templates/`, `amper new` or the engine's own
Cargo patches, run these from the repository root. They need the `amper` command, Python 3 and Node:

```sh
cargo build -p amper_tools --bin amper
bash templates/smoke.sh        # native: run, draw, test and break all six templates
bash templates/smoke-web.sh    # browser: needs wasm-bindgen, Playwright and Chromium
bash templates/smoke-relocate.sh  # Linux: export the race and run it from another folder
```

`smoke.sh` needs a Vulkan adapter, a software one is enough. `AMPER_HEAVY`, `AMPER_LOCK_RUNNER` and `FANOUT` only
matter on a shared machine. Leave them unset elsewhere.

The two scripts do not cover the same templates:

| Template | `smoke.sh` | `smoke-web.sh` |
| --- | --- | --- |
| blank, third-person, top-down | one step, a drawn picture | built and started on WebGPU and WebGL2, saved settings |
| platformer | one step, drawing commands, its tests | built, not started |
| multiplayer | both clients join over QUIC, its tests | not run: `smoke.sh` runs its separate page's script in Node |
| vr | one frame for two eyes, its tests | not run: `smoke.sh` runs its separate page's script in Node |

No script opens a window, plays a starter to its end or checks the sound.

## The CI image

`ci/Dockerfile` pins every input: the Ubuntu base by digest, apt by a `snapshot.ubuntu.com` timestamp, Mesa by a
version the build asserts, rustup-init, cargo-deny, wasmtime, Node, `wasm-bindgen` and Chrome for Testing by
checksum, and the RustSec advisory database by commit. The image holds the toolchain in `rust-toolchain.toml` with all three targets, so no job downloads the
Windows standard library. `ci/build-image.sh` builds it and prints the tag,
`amper-ci:<toolchain>-mesa<Mesa version>-<hash of the Dockerfile>`. No registry is involved: each Docker host builds
the image itself, and the pins are what make two hosts' images the same.

The exact goldens (`debug_views`, the cosmetics frame in `amper_client`'s headless tests) are byte for byte against
lavapipe, so they belong to one Mesa version. To change a pin:

1. Edit it in `ci/Dockerfile`. Moving `APT_SNAPSHOT` can move Mesa: the build fails and names the version it found;
   put that in `MESA`.
2. Run `ci/build-image.sh` on every Docker host that takes amper jobs.
3. Run the `lint` and `check` scripts in the new image (the command at the top of this page, with
   `CARGO_TEST_SCOPE=full`). If Mesa moved and an exact golden fails, re-bless it with a line in
   `tests/golden/BLESS.md`.
4. Set `AMPER_CI_IMAGE` in `.gitboy.yml` to the new tag.

The GitHub macOS job builds the networked client and Metal pipelines and
runs the iOS simulator checks. Windows and macOS run the sound tests.
The Android and iOS jobs also lint the sound tests, and the browser lint
includes the sound library.

## Measuring gameplay lighting on Linux

The full gate defaults to four software rasterizer threads and one test
thread. Use an idle runner and the same Mesa image for both runs. Set
`LP_NUM_THREADS=4` and `RUST_TEST_THREADS=1` for the workspace run, then run
`LP_NUM_THREADS=4 cargo test --locked -p amper_render --lib gi::tests::gameplay -- --nocapture --test-threads=1`.
Compare the difference between lighting on and off at each quality.
The CPU limit remains 100 ms. Record other jobs sharing the machine
when investigating a miss.

## The dependency check

For an offline check in the pinned image, run `ci/deny.sh`. It runs `cargo deny check advisories licenses sources` against `deny.toml`. cargo-deny
reads the advisory database built into the image and fetches nothing, so the result depends only on `Cargo.lock`,
`deny.toml` and the image. The script prints the database's commit and date, and warns when it is over 30 days old;
advisories published after that date are seen only after `ADVISORY_DB` in `ci/Dockerfile` moves. Crates used only by
tests are not checked (`--exclude-dev`), because cargo-deny 0.22.2 panics on `amper_client`'s dev-dependency on
itself.

An advisory is ignored only by its ID in `deny.toml`, with the reason beside it.

## Browser check

`ci/browser-check.sh` runs the engine's browser-only code in headless Chrome. It builds the `browser_check` example
(`crates/amper_client/examples/browser_check`) for `wasm32-unknown-unknown`, binds it with `wasm-bindgen`, serves it
on loopback and drives it over the DevTools protocol (`ci/browser/check.mjs`, plain Node with no packages). All
input goes through CDP's `Input` domain, so the page sees trusted events. The train's `browser` job runs it in the CI
image with `--allow keepalive`. The image has Chrome for Testing, Node and the `wasm-bindgen` CLI, each pinned in
`ci/Dockerfile`; when `Cargo.lock` moves the `wasm-bindgen` crate, move `WASM_BINDGEN` there too, or the script
exits 77 and the job fails.

```sh
ci/browser-check.sh                      # WebGL2 on SwiftShader
ci/browser-check.sh --backend all        # WebGL2, then WebGPU
ci/browser-check.sh --hidden-seconds 60  # hide the tab for a minute in the session checks
ci/browser-check.sh --long-hidden-seconds 420  # measure keepalive gaps over 7 minutes hidden, per transport (below)
ci/browser-check.sh --allow keepalive-wss
```

| Check | What must hold |
| --- | --- |
| `load` | The shell reports a presenting canvas and the game keeps presenting frames. |
| `loader` | `fixture.zpak`, served in 1 KB chunks, streams to completion; progress matches the file; the streamed pixels are released; a screenshot shows the texture's colour on the quad. |
| `audio` | No audio before a gesture; an untrusted event does not unlock it; a trusted click does; a cue reaches the output; after a suspend it runs again and a cue plays. |
| `press` | A mouse or touch press on a button that a text field gives focus to activates it once on release. It sends the whole line, an unfinished composition included, and the game's keys work afterwards. |
| `text` | A click on the field moves the keyboard to the hidden input; typing, Enter, paste, Tab and Escape do what they do natively; the game's key stays quiet while typing. |
| `held-key` | A key held while the field takes the keyboard is released for the game (#100). |
| `menu-keys` | After Enter in a menu, and after Enter closes it, the game's own keys still arrive, once each. So does F7 on a slider and in a text field. |
| `menu-focus` | Space presses a menu button once. Shift+Tab goes from the button to the text field and out again. A menu that opens over another takes the focus and gives it back. A menu that closes under a slider or an edited field leaves the keyboard with the game. A key held across a focus move does not stay held. After each step the game's own key arrives once. |
| `menu-held-enter` | The repeats of a held Enter do not press the button of the menu that the first press opened. |
| `menu-tab-return` | A menu button that had the keyboard before a tab switch still takes Enter once afterwards, and the game's own key arrives once. |
| `close-keyboard` | Closing the on-screen keyboard, or touching empty space, stops editing and the keyboard stays closed. A mouse click there does not stop editing. |
| `audio-typing` | A context suspended while the hidden input has the keyboard gets a resume request within 2 s of game time and actually runs again. The engine can request it through its periodic recovery or the typed key. |
| `hidden-tab` | A hidden page tells the game. The first restored frame's step fits the visible time measured in the page. |
| `page-away-save` | A save the game asks for in `suspended` is in `localStorage` before a `pagehide` for the back/forward cache returns, once each time the page goes. The page events are synthetic. |
| `page-close-save` | In a tab of its own, a save asked for as the tab is hidden is stored without a frame, and one asked for in `suspended` is stored when the tab is really closed. |
| `keepalive` | The page joins a match on a loopback server over WebTransport pinned to the server's certificate hash. With a key held, the tab is hidden for at least 10 server-clock seconds and 330 match ticks. While hidden the server holds the seat's sends until the match has sent 32 keyframes (about 9 s, since it resends one every 250 ms to a seat that stops acknowledging), then sends them at once, and the hidden time lasts at least 1 s past that: twice as many keyframe streams as a client reads at once reach the page together, as after a stalled path recovers. The server keeps the seat, the controlled entity stops within 300 ticks of the last active input and remains still for at least 30 ticks, and the controlled entity moves again when the tab is shown, with no reconnect. Then the page leaves: the Leave frame reaches the server before the close, with code 0. |
| `keepalive-wss` | The same over WSS. |
| `keepalive-interval-wss` | The WSS check with a 1 s keepalive interval (`keepaliveInterval=1000`). The match observes valid input on at least three polls while hidden. The page checks for early sends and missed opportunities on delivered worker callbacks. The match enforces its own idle deadline. |
| `keepalive-off`, `keepalive-off-wss` | The negative control: the page clears the transport keepalive (`keepalive=off`), and the match must close the seat with code 6 on its first step with at least 5 s of valid input silence. The page must see the same close code. |
| `webgpu` | With `--backend webgpu`, first, a page with no engine code can complete five WebGPU submissions and presentation callbacks while keeping its device. |
| `console` | No console error, exception or panic during the run. Each error names the check that was running when it arrived. |

Each session check (`keepalive*`) opens a fresh page marked `check=<name>` and waits for that page's own session.
Only a page error raised during the check ends that wait early, and the failure names what had not happened yet (the
page loaded, its state published, the session live), so an error left by an earlier check fails `console`, not the
next session check.

A failed or skipped check fails the run unless `--allow` names it. Exit statuses: 0 passed, 1 a check failed or was
skipped, 2 a setup error, 77 no Chrome, Node or matching `wasm-bindgen` on this host. `--keep` leaves the
screenshots in `$CARGO_TARGET_DIR/browser-check/<backend>/`.

The match server is the same example built natively with `net-server`
(`cargo run -p amper_client --features net-server --example browser_check -- --serve`). It serves WebTransport and
WSS on one loopback port with a dev certificate, plays the practice example's rules, and prints its events and the
controlled entity's position as JSON lines, which the script reads. Chrome runs with `--ignore-certificate-errors` so WSS
accepts that certificate.

The page publishes its state as JSON in the canvas's `data-check` attribute and takes commands through `data-cmd`.
`fixture.zpak` is checked in; `cargo run -p amper_client --example browser_check -- --write-pack FILE` rebuilds it.

### Hidden tab under load

`--long-hidden-seconds N` is a measurement, not part of the default run. In place of the session checks it hides the
tab for N seconds on WebTransport, then on WSS (`--long-transport` picks one), while the match server sends a 1 KiB
control frame four times a second. It prints the longest gap between keepalives the server received in each
stretch of the hidden time (0-1 min, 1-5 min, after 5 min, where Chrome changes its throttling), next to the
longest pause of a 250 ms page timer. Three more options put it under load:

| Option | What it does |
| --- | --- |
| `--long-burn N` or `auto` | N busy processes for the hidden time. `auto` is one per CPU the run may use: the container's limit (`/sys/fs/cgroup/cpu.max`), else the host's cores. They are killed when the script ends, also on a signal, and stop by themselves if it is killed. |
| `--long-stall AT:SECONDS[,AT:SECONDS]` | AT seconds into the hidden time the match server sends the seat's connection nothing for SECONDS: no snapshot, no control frame. The connection stays open. Entries are in order, 1 s or more apart, and end within the hidden time. |
| `--long-output FILE` | The numbers as JSON (default `keepalive-long.json` next to the served page). |
| `--long-tick timer` | The page has no `Worker` (`keepaliveWorker=off`), so the transport's keepalive ticks on the page's throttled timer alone, as it does where no worker can start. The default, `worker`, leaves the page as it is. |

```sh
ci/browser-check.sh --long-hidden-seconds 480 --long-burn auto --long-stall 60:2,120:5,330:2,360:5,390:70
```

A page that is not polled sends its keepalive when traffic arrives, so a stall leaves only the transport's own
ticks to send it: a worker's, which a hidden tab does not throttle, or with `--long-tick timer` the page's timer,
which it does. The run counts the messages workers post the page while it is hidden and prints which ticks the
keepalive had. Each stall gets a line with the longest gap between two keepalives that overlapped it, timed by the server, the
longest timer pause over the same time, and whether the seat's connection was still open at the next stall:

```
keepalive-long: hidden 30 s; 0-0.5 min: keepalive gap 0.50 s, timer gap 1.00 s; seat kept
keepalive-long: keepalive ticks from a worker (120 messages while hidden, 4.0 a second)
keepalive-long: stall at 18 s for 5 s: keepalive gap 0.50 s, timer gap 1.00 s, seat kept
```

With `--long-tick timer` the same stall leaves a gap of 1 s, the throttled timer, and on WSS after 5 minutes
hidden a gap as long as the stall (2.2 s, 5.0 s and 47 s for stalls of 2 s, 5 s and 70 s, measured before the
transport had a worker, #118).

The stall is the example server's (`--stalls`, a `stall SECONDS` line on its stdin; the session checks' burst is a
`burst KEYFRAMES` line): it drops the seat's datagrams, holds its control frames and newest keyframe until the stall
ends, and sends no control frames of its own. QUIC
keep-alives and WebSocket pings, every 2 s, go on, as on a real server; no page script sees them. In the
measurement the match keeps a silent seat for the hidden time plus 600 s (`--silent-close`, where the default
closes one after 5 s) and the page's keepalive limit is raised by the same amount, so a gap of a minute is
recorded instead of ending the run. A silent seat's held input is still released after 3 s. `gap over N s` means
no keepalive came after the stall before the tab was shown.

Only a broken harness fails the measurement: the `load` check, no join, or the match server or Chrome gone. A
long gap, a closed seat and what the page does when shown again are printed (`note:` lines) and written to the
JSON, and the other checks are allowed to fail.

Headless Chrome 157 on the GPU test host exposes a SwiftShader WebGPU adapter with `--enable-unsafe-webgpu`, but loses the device
about 10 ms after the first canvas frame, on a page with no engine code. So the software WebGPU run stops at its
`webgpu` check there.

### On a real GPU

```sh
ci/browser-check.sh --backend all --hardware
```

`--hardware` drops the SwiftShader flags, prints the adapter in the `load` line and fails when it is a software
one. On a WSL host it starts the Chrome installed on Windows through interop (`AMPER_CHROME` names another
`chrome.exe` by its `/mnt/c` path), headless, with its profile in a directory under the Windows `TEMP` that it
removes afterwards. The page, the match server and the DevTools connection all use loopback, so WSL needs
`networkingMode=mirrored` in `.wslconfig`. The script exits 77 on a WSL host whose Windows has no Chrome. On the GPU test host
(29 Nov 2026, Chrome 158, RTX 3080) all thirteen checks pass on WebGPU and all twelve on WebGL2, at about 57
frames a second.

`--build-only` builds the page and the match server and stops; `--no-build` checks what that left and needs only
Chrome and Node. Use these two steps to separate container builds from hardware checks.

## Reproduce the Windows build

From a Linux checkout with the Rust toolchain in `rust-toolchain.toml` installed, run `bash ci/windows-build.sh`. The script caches the Windows Rust standard library, Zig 0.17.1 and cargo-zigbuild 0.24.1 under `${CARGO_HOME:-$HOME/.cargo}/amper-windows-ci`. The first run needs access to Rustup's distribution server, ziglang.org and crates.io.

The shipping build targets `x86_64-pc-windows-gnu`, matching the game's Steam package. It compiles the windowed `practice` example with `net` and checks the Steam-enabled `amper_platform` library.

Build the same windowed fixture for Linux to compare executable sizes. See the [native size report](native-size.md) for the 20–40 MB budget and build commands.

## Windows and macOS lint

`ci/cross-lint.sh` runs `cargo-zigbuild clippy --workspace --all-targets` and the Steam-enabled `amper_platform`
for `x86_64-pc-windows-gnu` and `aarch64-apple-darwin`, with `-D warnings`. cargo-zigbuild gives `ring`'s build
script a C compiler for each target, and Clippy links nothing, so neither the Windows nor the macOS SDK is needed.
The macOS Rust standard library is downloaded once into the Windows cache
(`$CARGO_HOME/amper-windows-ci`). It proves the code for those targets compiles and is lint-clean; nothing runs
on macOS.

## The Windows GPU check

`ci/windows-gpu-check.sh` runs the engine with D3D12 on the Windows host's real GPU. It runs on a WSL host such
as the GPU test host: it cross-builds `amper.exe`, the debug-view fixture and the shipping `practice` example, and starts them on
Windows through interop, in place, from the WSL filesystem, with `WGPU_BACKEND=dx12`.

| Check | What must hold |
| --- | --- |
| `adapter` | Every run reports a D3D12 adapter that is not a software one (WARP). `--allow-software` accepts WARP. |
| `debug-views` | The ten debug views of `tests/golden/debug-views` against the lavapipe references: mean channel difference at most 2 of 255, at most 2% of pixels more than 8 away. |
| `ui-kit`, `vfx-overlap` | `amper golden --backend any` and `amper vfx-sheet --check-overlap` against the lavapipe references: FLIP mean at most 0.05, FLIP p99 at most 0.30, SSIM at least 0.95, for the frame and each mask. |
| `practice` | The windowed shipping example builds its pipelines, presents 30 frames (`--frames N`) and exits with status 0. It opens a window on the Windows desktop for a few seconds, and quits through `AMPER_PRACTICE_QUIT_AFTER_FRAMES`. |

The limits are the script's own, for a GPU other than lavapipe. The exact and blessed comparisons stay with
lavapipe in `cargo test -p amper_tools --features golden`, and the manifests' thresholds are printed beside each
score, unchanged. On the GPU test host's RTX 3080 (driver 32.0.16.1088, 29 Nov 2026) the debug views are within one level of
lavapipe in every channel, the ui-kit frames score FLIP mean 0.0004, and the VFX overlap scene scores FLIP mean
0.0032 and p99 0.055 for the frame, 0.031 and 0.143 for the crossings mask. Those overlap scores are outside its
manifest thresholds (0.008/0.05 and 0.018/0.15), from the edges of thin lines and quads.

`--build` and `--run` are the two halves: the first needs no Windows, the second no Rust toolchain. Exit statuses:
0 passed, 1 a check failed (frames and reports stay in `$CARGO_TARGET_DIR/windows-gpu-check/out`), 2 a usage or
setup error, 77 no Windows interop, so the check was skipped, not passed. The golden capture prints
`amper:golden-adapter name="…" backend=… type=…` on stderr, which is where the adapter comes from.

## The game build

The release train's `game` job (`ci/game-check.sh`) checks a downstream client against the engine commit under
test. It runs `cargo check --workspace --all-targets` and checks the client with `--features heap-scopes --all-targets`
in the CI image. It runs in the heavy pipeline.

- **Where the game comes from.** A job token reads only its own repository. The script uses the downstream clone
  on the Docker host. Automatic discovery requires Python 3.11. Set both overrides on older hosts.
  Without overrides, the script looks for one checkout under
  the runner account’s Projects directory with an `AMPER_REV` file and a client crate with the `heap-scopes` feature. Set `AMPER_GAME_SOURCE` to the clone path and
  `AMPER_GAME_CLIENT` to the client package if discovery is ambiguous. The output names the host and account.
- **Keeping the clone current.** The script fetches the release branches there first, and the LFS content of `data/` (the game's build scripts read it) when the clone lacks it. A job's `HOME` is a job directory, so it has no login and both fetches fail unless `AMPER_GAME_RUNNER_LOGIN=1` lets them run with the `HOME` of the account the runner runs as, where its saved gitboy login is. Without it the script uses what the clone last fetched and says how old that is, and a missing LFS object fails the job with the `git lfs fetch` command to run on that host.
- **Which commit.** The newest `release/*` branch, or `main` when that branch has already landed there. `AMPER_GAME_REF` names another branch or commit.
- **How it is built.** The game is checked out beside the engine checkout, so its `../amper/crates/...` dependencies are this commit. Cargo runs without `--locked`; when the engine moves the game's `Cargo.lock`, the job says so.
- **What it prints.** One `PASS` or `FAIL` line per command, then each distinct compiler error on one line (`path:line:col: error[E...]: message`). Inspect the runner logs for details.
- **Cache.** `cargo check` writes metadata only, which sccache does not cache, so the job keeps `target/game-check` in its checkout and clears it when it passes `AMPER_GAME_TARGET_LIMIT_GB` (8).

Run it from a checkout on a Docker host: `AMPER_CI_IMAGE=<image in .gitboy.yml> bash ci/game-check.sh`. Exit status 0 is a build or an allowed break, 1 a break, 2 a check that could not run.

Game code that builds an engine context itself breaks on every field the engine adds. `SimCx`, `UiCx` and `ShellCx` have `reborrow()` for a `Game` that wraps another, and `ShellCx::detached(settings, requests)` for a test that calls `Game::shell_event`; use them instead of a struct literal.

## Game performance

`ci/game-perf.sh` measures each downstream game built against the engine commit under test: cold and warm
startup (`amper:first-present`) and frame time (p50 and p99). It records the medians in
`perf/games/<engine version>-<platform>.json` and compares them with the record of the newest earlier release on
the same platform. With no earlier record there is nothing to compare, which is not a failure.

Each metric's median over this run's launches is compared with the baseline's median. The spread is the
interquartile range of this run's launches plus that of the baseline's, as a share of the baseline's median, so
a single stray launch neither hides a regression nor looks like one. Each line prints the verdict, the change,
the spread and both full ranges:

| Verdict | When | Result |
| --- | --- | --- |
| `PASS` | At most 10% slower | passes |
| `FAIL` | More than 10% slower, and slower by more than the spread | exit 1 |
| `NOISY` | More than 10% and up to 25% slower, within the spread | passes, named in the result line |
| `INCONCLUSIVE` | More than 25% slower but within the spread | exit 3 |

Two more cases are `INCONCLUSIVE`. One is more than 10% slower with fewer than three launches on either side, which
do not measure a spread. The other is a baseline whose own interquartile range is above 25%, when this run's median is
more than 25% above the baseline's lower quartile: slow launches may have lifted the baseline's median above a
regression. Records from before per-launch samples compare on the median alone.

After an `INCONCLUSIVE`, rerun on a quiet host with more `--runs`. If the baseline is the uneven side, a rerun of
this commit cannot settle it. Measure the last release again on the same host with
`ci/game-perf.sh --runs 9 --no-record` in a checkout of its tag, then compare the two results folders with
`report --baseline`. That also settles a change that may come from the host, its driver or a different CPU
list. The spread covers one series only, so a host that stays slower for a whole series still looks like a
regression. The committed record stays as it is.

```sh
AMPER_GAME_PERF_LIST=~/game-perf.txt ci/game-perf.sh                 # Linux, Xvfb and Lavapipe
AMPER_GAME_PERF_LIST=~/game-perf.txt ci/game-perf.sh --windows       # Windows desktop, D3D12, from WSL
ci/game-perf.sh --only alpha --runs 9 --no-record                    # one game, nine pairs, no record
python3 ci/game-perf.py report <results dir> --no-record             # replay a run's verdict
python3 ci/game-perf.py report <results dir> --no-record --baseline <older results dir>/record.json
```

- **The game list.** `AMPER_GAME_PERF_LIST` names a local file outside Git, one game per line:
  `ALIAS SOURCE PACKAGE [dir=DIR] [bin=BIN] [ref=REF] [ARGS...]`. The alias is the only part that reaches the
  record, so pick a neutral one; the script refuses an alias that matches `AMPER_GAME_NAMES` or
  `AMPER_PRIVATE_PATTERNS`. `SOURCE` is the host's clone, `DIR` the workspace inside it (default the root),
  `BIN` the client's binary (default the package name), `REF` the commit (default `origin/main`) and `ARGS`
  are passed to the game.
- **How it is built.** A disposable `git clone --shared` of the source at `REF`, with LFS content from the
  source's store, in `$CARGO_TARGET_DIR/game-perf-src`. The source clone is left alone. A `[patch]` in that
  checkout's `.cargo/config.toml` points every engine source in the game's `Cargo.lock` at this checkout,
  together with the engine's own `wgpu-hal` patch, so Cargo runs from the game's build scripts see it too.
  `cargo update -p` then moves the locked engine packages to it, and the build is checked to contain no
  engine crate from anywhere else. Linux builds use
  `cargo build --release` with the engine's toolchain; Windows builds use the [Windows cross toolchain](#reproduce-the-windows-build).
  Release builds drop debug info (`CARGO_PROFILE_RELEASE_DEBUG=false`) to save disk, and the checkouts are
  removed at the end unless `AMPER_GAME_PERF_KEEP=1`. A game that does not build is recorded as an error and
  the others go on.
- **How it is measured.** Each run is a cold launch with an empty `AMPER_PROFILE_DIR`, then a warm launch
  reusing the profile the cold launch left. `AMPER_FRAME_STATS=2+10` makes the engine ignore the first 2 s
  after the first present, then print one `amper:frame-stats` line with the p50, p99 and maximum interval
  between presented frames over the next 10 s (`AMPER_GAME_PERF_WINDOW` changes it). The game is stopped
  once that line arrives, or after `AMPER_GAME_PERF_TIMEOUT` (240 s). Five runs by default; the record holds
  the medians and every sample. The games take turns, one cold and warm pair each per round, so a host that slows
  down for part of the series widens every game's spread instead of shifting one game's median. Startup is cumulative from shell start, as in the [engine check](releases.md#performance-before-every-tag).
  Frame percentiles are medians over all launches of a game.
- **Linux.** One Xvfb server at 1920×1080, Lavapipe through `VK_ICD_FILENAMES` (`AMPER_LVP_ICD` names
  another ICD file), `LP_NUM_THREADS=4` and a null ALSA device. Every launch is pinned with `taskset` to the
  same `LP_NUM_THREADS + 2` CPUs, the highest the script may use, so the game and the rasteriser threads
  inside its process do not move to other cores from one launch to the next. Only the launched games are pinned.
  A host without a CPU to spare beyond those, or without `taskset`, runs unpinned and says why.
  `AMPER_GAME_PERF_CPUS` sets another CPU list, or `none` to not pin; a list with unavailable CPUs or with fewer
  than `LP_NUM_THREADS` is an error. The record keeps the list, and a comparison between different lists prints
  a `NOTE`. Results are labelled `Linux lavapipe` and
  name the Mesa version; compare records from the same Mesa. Lavapipe frame times are CPU bound: two quiet
  runs of the same commit on a shared 20-core host differed by up to 20% in p50 and more in p99 before pinning
  and the spread rule.
- **Windows.** On a WSL host with interop, the game runs on the Windows desktop with D3D12 and DXC beside
  the executable, in a folder under the Windows `TEMP`. The run starts only when the desktop has had no input
  for `AMPER_GAME_PERF_IDLE` seconds (600) and no game is running: no process named after a listed binary
  or in `AMPER_GAME_PERF_PROCESSES` (comma separated, for installed builds). That is
  checked before the builds and again before the first launch, never during the series, because a game
  window resets the last-input time. Otherwise the script exits 75. The label names the adapter, for example
  `Windows D3D12 RTX 3080`. The working directory stays in the WSL checkout, so files a game reads by a
  relative path come over `\\wsl.localhost`. That slows startup compared with an installed build; compare
  Windows records only with each other. An idle desktop may have its display asleep or locked, and Windows
  then paces presentation itself: the first record (0.3.9) shows a steady 78 to 95 ms p50 for every game.
  Its frame times guard against that state changing, not against the GPU's real frame time. Windows launches
  are not pinned.
- **Shared hosts.** Like `ci/perf-check.sh`, every launch waits for a quiet host (`ci/perf-step.py`) and
  takes the capture lock of `AMPER_LOCK_RUNNER`. Builds go through `AMPER_HEAVY`. A launch that finds the
  host busy is retried `AMPER_GAME_PERF_RETRIES` times (3), each after a wait of up to five minutes, before the script exits 75.

The `game-perf` job runs it on a Linux GPU runner in the heavy pipeline when the pipeline has
`AMPER_GAME_PERF=true` or runs on a `release/*` branch. The runner provides `AMPER_GAME_PERF_LIST`. The job keeps
`perf/games` as its artifact; commit the new record with the release. Exit statuses: 0 passed, 1 a regression,
2 a setup error or a game that could not be built or measured, 3 inconclusive, 75 busy: retry later.

## D3D12 shaders and FXC

On Windows, Auto tries D3D12 first and falls back to Vulkan if no compatible D3D12 adapter is available. `WGPU_BACKEND` overrides Auto. Players can select either backend explicitly. For D3D12, wgpu translates WGSL to HLSL with naga, and the client loads DXC only from beside its executable. It uses Windows FXC (`d3dcompiler_47.dll`) if DXC is absent or leaves no usable D3D12 adapter or surface. The GNU Windows target cannot link static DXC. Avoid wgpu's Auto mode because it can pick up an SDK from PATH.

Run both compilers on the same Windows GPU build from WSL:

```sh
ci/windows-gpu-check.sh --build
ci/windows-gpu-check.sh --run
dxc=$(ci/fetch-dxc.sh)
ci/windows-gpu-check.sh --run --dxc "$dxc"
```

The fetch script verifies the SHA-256 of Microsoft's DXC v1.8.2505.1 archive and prints the x64 directory. The plain run removes both DLLs. The DXC run installs both beside the binaries. Each checks the compiler in the golden and practice logs, so an unexpected fallback fails the run.
The DXC run also replaces `dxcompiler.dll` with an invalid file for one short `practice` launch, checks for exactly one FXC retry and a first present, then restores the library.

Use a Windows-native folder for startup measurements. `ci/windows-gpu-check.sh` runs from the WSL filesystem, so Windows loads the 18 MB compiler through `\\wsl.localhost`. This can add about two seconds to a DXC launch. Copy the executable and both DLLs to a Windows folder before comparing first-present times.

FXC rejects some shaders that every other backend accepts. Vulkan, WebGL2, the goldens and naga validation can all pass while a Windows player's client panics creating a pipeline. A custom material failed with `internal error: argument pulled into unrelated predicate`: one fragment path had two `discard`s, and the second sat under a branch that also computed a value used afterwards. Gather the conditions into one flag and discard once. The `X4000: use of potentially uninitialized variable` warnings that came with it named functions with early returns and were harmless.

`ci/fxc-check.sh` compiles with the real FXC. It runs on a WSL host: a zig-built driver (`ci/fxc/fxc_check.c`) runs on Windows through interop and loads System32's `d3dcompiler_47.dll`. Naga translates every entry point the way wgpu-hal does for FXC (shader model 5.1, bounds checks, loop bounding). The script then compiles each one twice, with the release flags (`D3DCOMPILE_ENABLE_STRICTNESS`) and with the debug-build flags.

The amper modules are `amper_render::fxc::engine_shaders` plus the UI, VFX, shell, practice and golden stand-in shaders in `crates/amper_render/tests/d3d12_fxc.rs`. That is 479 entry points today, each compiled with the release and the debug flags, and all of them compile.

The check also holds every compile to a budget: 30 s of FXC CPU time for one shader. wgpu has no pipeline cache on D3D12, so a D3D12 player waits for every one of these compiles on every launch, and FXC's time grows much faster than the shader it is given. The 0.3.0 lit material took 94 s where 0.2.0 took 2 s, which left Windows players on a blank window for minutes. The driver measures CPU time, not wall time, so a busy host does not fail the check, and it prints the total and the five slowest shaders after every run. `AMPER_FXC_BUDGET_MS` changes the budget and `0` turns it off. Lower the default in `ci/fxc/fxc_check.c` when the shaders get cheaper.

What makes a shader slow for FXC is how much code lands in one entry point, and how it exits. FXC inlines every call, and it turns each early `return`, `break` and `continue` into flags over the rest of the function. To keep a lit shader inside the budget:

- Call a large function from one place. Two calls with different arguments can share one call inside a loop whose bound comes from a uniform, as `pbr_terms` does for its lights and its two shadow lookups.
- Give a large function one exit: set a result and fall through instead of returning from inside nested loops. `gi_resolve.wgsl` compiles 40% faster this way than the same logic with early returns.
- Compute a value once and branch afterwards when two paths need the same call.

Measure the frame cost of such a change on a real GPU before keeping it. The first two rules above cost nothing when the shader runs, but sharing the indirect light's call did: on an RTX 3080 with Vulkan the lit pass ran 15% slower with one shared call into the two grids than with two calls whose grid offset is a constant. So that sharing is for D3D12 alone. `gi_resolve.wgsl` declares `const GI_SHARED_CALL = false;`, the renderer sets it to `true` in every module a D3D12 device compiles (`d3d12_wgsl` in `geometry.rs`), and the shaders that sample the indirect light branch on it. `fxc::shaders` applies the same change, so the check compiles the D3D12 form. `gi::tests::cornell` resolves every image through both forms and requires them to agree.

`--prepare` builds the driver and writes the HLSL and manifest, and needs no Windows. `--run` starts the driver on what `--prepare` left, and needs no Rust toolchain. With neither, the script does both.

Exit statuses:
- 0: everything compiled within the budget.
- 1: a shader failed or took longer than the budget. FXC's messages are printed, and the HLSL and manifest stay in `$CARGO_TARGET_DIR/fxc-check/shaders`.
- 2: a setup error.
- 77: no Windows interop, so the check was skipped, not passed.

A game checks its own shaders by passing WGSL files or directories:

```sh
path/to/amper/ci/fxc-check.sh path/to/game-wgsl
```

Each file is one complete module, exactly as the game registers it:
- `NAME.material.wgsl`: a `MaterialModule` source, checked for each preset and joint palette layout.
- `NAME.grade.wgsl`: a `PostProcess::ldr_grade` hook.
- `NAME.vfx.wgsl`: the text given to `register_quad_shader`.
- `NAME.wgsl`: any other module, checked as is.

A game test built with `amper_render/fxc` can also call `fxc::material_shaders`, which covers the debug views of its passes too, then run the driver through `AMPER_FXC` (see `amper_render::fxc`).

The `fxc` job runs the script on every train, over amper's shaders ([jobs on the Windows host](#jobs-on-the-windows-host)). A game's shaders are checked from the game's side, as above.

The full CI lane runs `cargo test -p amper_render --features fxc --test d3d12_fxc` in Docker. That writes the HLSL for every module and so proves naga can translate it. FXC-specific failures require the native FXC check.

## Metal shaders

Apple compiles a shader for its chip when the pipeline is built, and that compiler can abort on source that naga and every other backend accept. Two tests of the box around the local lights in one lit shader were enough on M3, M4 and M5 and on the A17 Pro and newer, under macOS and iOS 26 and 27; M1, M2, A15 and A16 compiled it. Only the High and Medium forms failed, so a check of the Mobile form alone would have passed.

`ci/metal-check.sh` compiles the fragment shaders of the stock, emissive and golden stand-in materials for each preset. Every heavy run has it as the jobs `metal-source` (Linux, writes the Metal source) and `metal` (a Mac, compiles it), and `gitboy ci run --lane metal` starts those two alone. The Mac builds each pipeline with its own driver, optimized for speed as wgpu does. With the Metal toolchain installed it then compiles each one for the chips in `AMPER_METAL_CHIPS`, by default M3, M4, M5, A17 Pro, A18 and A19.

Exit statuses are 0 when everything compiles, 1 when a shader fails, 2 for a setup error and 77 when the host is not a Mac.

When a shader fails, empty one function after another in the file named in the report until it compiles; `Failed to encode` in the message is the compiler giving up on an instruction, not an error in the source.
