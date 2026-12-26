# Warm captures

For a tick range, see [Replay clips](clips.md).

On Unix, run one server at a stable socket path for each game on the render host.
Keep the socket directory private. A caller can ask the renderer to write a PNG
with the server's permissions. Use distinct absolute output paths and create
their parent directories first.

## Try the engine scene

Build the `amper` binary from `amper_tools` with the `golden` feature.
In one terminal, start the Lavapipe test scene.

```sh
mkdir -p -m 700 "$HOME/.amper"
amper capture serve --socket "$HOME/.amper/cube.sock"
```

From another terminal, request a two-frame screenshot.

```sh
amper capture request --socket "$HOME/.amper/cube.sock" \
  --json '{"scene":"cube","size":[640,360],"frames":2,"camera":[3,2,4],"png":"/tmp/cube.png"}'
amper capture status
```

The first request loads the model and warms the pipelines. Stop the server
with Ctrl-C and repeat the request to exercise cold fallback. Restarting the
server reclaims its stale socket. A second server using that path fails.

For a Linux comparison, run `python3 scripts/capture-bench.py /path/to/amper`.
It times ten separate cold processes, primes one server outside the timer,
then times ten client processes. It checks the PNG hashes and samples the
host's one-minute load average before each batch and after each request.
This includes unrelated host work and can lag short runs.

## Connect a game

Use `amper_tools::capture::serve(socket, render)` inside the game. The callback
runs serially in accept order on the calling thread. With the `golden` feature,
`capture::headless(create, setup)` builds this callback. The factory receives
the request and returns a `Headless<G>` at its size. Load packs and register
models there. Setup receives the retained client and the request before every
shot. Reset input and game state, apply the fixture, camera and UI, and reject
unsupported settings. The helper steps the frames and saves the screenshot.
Its clock continues across requests. A size change rebuilds the client, and so
does a request whose setup, frames or screenshot failed: a setup that stopped
halfway can leave input behind. To refuse a wrong screen or scene name without
loading the packs again, check the request before the callback gets it:

```rust,ignore
let mut render = capture::headless(create, setup);
capture::serve(socket, move |request| {
    check(request)?;
    render(request)
})
```

Restart after changing packs or code.

To use the CLI wrapper, pass `--game-cmd /path/to/executable` on both commands.
The executable handles two argument lists.

- `capture-serve SOCKET` calls `serve` with the retained renderer.
- `capture-cold JSON` parses a `Request`, calls a fresh renderer once and exits
  successfully only after saving the PNG. Send diagnostics to stderr.

A Rust caller can use `capture::request(socket, &request, cold_callback)`.
Only a missing or refused socket runs the fallback. Both callbacks already
hold a slot. Acquiring a second one can deadlock.

## Wire format and queue

Send one JSON line per connection, up to 64 KiB including the newline.
Supply a nonempty `scene` or `screen`, pixel `size` (1–8192 per dimension),
`frames` (1–10000) and an absolute `png` ending in `.png`. Optional `camera`
and `fixture` are game-defined JSON. The cube accepts an eye position and
looks at the origin. A reply contains `png`, `cold`, `queue_us` and `capture_us`
or an `error` string. Queue time runs from acceptance to slot acquisition.
Capture time includes setup, rendering and PNG writing.

All participating processes sharing the host's `/tmp` must use the same
`AMPER_CAPTURE_SLOTS` (default 1, maximum 1024). This includes cold requests,
art gameview and portrait renders, and golden adapters. The limit applies
where rendering runs. Set it there for remote jobs. Status lists accepted
jobs by arrival with a PID and a slot number or `queued`. Across servers
the next available slot goes to a waiting process without a global FIFO
guarantee. Kernel locks release on process exit. Leave the lock files under
`/tmp/amper-capture-v1` in place.

## Verify a capture

Give each checkout its own Cargo target directory. Share the compiler cache
through the engine's `scripts/with-sccache` wrapper. It passes the checkout
root to the build so the adapter can embed its game and engine commits.
Run from the game root with a binary that links the capture helpers.

```sh
export CARGO_TARGET_DIR="$PWD/target"
../amper/scripts/with-sccache cargo build --bin renderer
export AMPER_ASSET_MANIFEST="$PWD/assets/manifest.json"
mkdir -p "$PWD/target/shot"
amper capture request --expect-rev "$(git rev-parse HEAD)" \
  --game-cmd "$PWD/target/debug/renderer" --socket "$PWD/target/renderer.sock" \
  --json "{\"scene\":\"menu\",\"size\":[640,360],\"frames\":2,\"png\":\"$PWD/target/shot/menu.png\"}"
cat target/shot/provenance.json
```

The check requires a stamped binary matching HEAD and the supplied commit
(full hash or at least seven hex digits). Update older servers before using
the new client. It sends `require_provenance` so older servers reject the
request before rendering.
Warm requests check the server. Rebuild and restart if Rust, shader or Cargo
sources are newer than the executable. Start the server with the same manifest
environment. Without a manifest, the digest covers the serialized request or
test inputs, excluding capture output paths. Missing Git or legacy adapter metadata appears as null.

Use a separate directory per result. Stills, clips and golden runs replace
`provenance.json` there. Still replies and golden JSON reports also include
`provenance`. Compare `built_game_rev` with `game_rev` and inspect the current
checkout's `dirty` flag, executable SHA-256, engine revision, profile and Unix
time. Set `AMPER_TEST_OUTPUT` to retain the online fixture's record beyond
fixture teardown in a unique subdirectory exposed as `Online::output`. Other native tests can call
`amper_provenance::Provenance::test(&inputs)?.write(output_dir)?`.

## Compare engine pins

Run `amper pins ../repo-a ../repo-b` for a table or add `--json` for rows
with `declared`, `built`, `live` and `drift`. With no paths or configuration,
the command checks sibling directories containing an `AMPER_REV` file.
It prefers the engine commit in the repository's `provenance.json` and falls
back to the resolved Git commit of `amper_core` in Cargo.lock. A lockfile
records resolution only. The `source` column identifies this fallback and
the table shows RESOLVED for a matching lockfile. Path dependencies need a build receipt.

For example, save this list in `pins.json` next to the repositories and run
`amper pins --config pins.json --json`.

```json
[
  {"path":"repo-a","provenance":"target/shot/provenance.json",
   "live":{"source":"deploy/receipt.json"}},
  {"path":"repo-b","live":{"source":"https://example.org/version",
   "pointer":"/build/engine"}}
]
```

Repository paths are relative to the config. File sources are relative to
the repository. HTTP(S) uses curl. The default JSON field is `engine_rev`
at the root or under `provenance`. Set `pointer` to a JSON Pointer for other
schemas. Missing revisions appear as dashes or null. DRIFT means known
revisions disagree, allowing Git prefixes of at least seven digits.

Batch uptake around one tested engine candidate per game per cycle. Capture
a fresh result after building, compare the pins before and after deployment,
and fast-track blocking fixes through the same checks.
