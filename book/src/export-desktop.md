# Export desktop and web builds

1. Open the project folder that contains your Cargo manifest. Put game data in
   `assets/`. The exporter copies this folder beside the game.
2. Open Export in the editor. Choose Linux, Windows, macOS or web. Select
   **Edit preset** and enter `--release --out "my build"`. For a workspace,
   add `--package my_game --bin my_game --assets games/my_game/assets`.
   Asset paths start at the working directory. You can also point `--assets`
   at a folder of cooked files.
3. Save your project. Run the export action. The equivalent terminal command
   is `amper export linux --release --out "my build"`. Without an output
   path the exporter uses `build/linux` or the corresponding platform name.
4. Run `game` or `game.exe` from the output directory. Use the target OS for
   native builds. Cross builds require the Rust target, linker and SDK.
   Choose a different architecture with `--target aarch64-apple-darwin`,
   for example. The desktop output is an unsigned executable.
5. For web, install the Rust target with `rustup target add wasm32-unknown-unknown`.
   Install the wasm-bindgen CLI version that matches the project. The blank,
   top-down and third-person starters need no feature edits. For a custom game, expose
   `webgpu` and `webgl2` Cargo features that select the client backends.
   Run `amper export web --release`. Serve `build/web` over localhost or HTTPS.
   The launcher tries WebGPU first and falls back to WebGL2. The WebGPU
   build uses SIMD. The WebGL2 build does not, so it also serves browsers
   without SIMD.
6. To package an existing build, use `--from path/to/executable` on desktop
   or `--from path/to/site` for a web folder containing `index.html`.
   A prebuilt site supplies all its own files. The exporter skips project assets.
   Choose a separate empty folder. Omit Cargo build flags in this mode.
7. Keep authored files outside the output folder. The next successful export
   replaces the entire package marked by `.amper-export`. Reserve this name
   for the exporter.

## Install a web game and play it offline

```sh
amper export web --release --title "Cat Garden" --offline art/icon.png
```

1. Give `--offline` a 512 by 512 PNG. The exporter copies it as `icon.png` and adds `game.webmanifest` and
   the service worker `offline.js`. `--title` names the page and the installed game.
2. Serve the folder over HTTPS or localhost. After the first start the browser downloads the whole export,
   including both backends. When that is complete the game starts without a connection.
3. Upload a new export over the old one to update. The browser downloads it in the background and uses it once
   every tab of the old version is closed. The browser checks each file against its
   export hash before installing the update. To turn off offline play, upload the ordinary generated export
   including its `offline.js`. It removes this game's caches and unregisters the old worker.
4. The browser limits storage for each site and may refuse a very large export. The game then keeps working
   online. Requests to your own server and to other sites always use the network.

These options need a page made by the exporter and do not work with `--from`.

## Leave source files out of a package

By default every asset is copied. If your game already loads cooked assets,
you can omit unused sources from desktop and built web exports.

```sh
amper export linux --release --exclude-asset originals --exclude-asset audio/build.py
```

Each path names one file or directory under the asset root, using its exact
spelling. No wildcard expansion or reference rewriting occurs. Check that
runtime paths still resolve. Missing, duplicate or overlapping exclusions
fail before the exporter replaces your package. Prebuilt web sites cannot
use this option.

## Faster D3D12 startup on Windows

Ship DXC to shorten the wait for shaders on each D3D12 launch. From the engine
checkout, run `ci/fetch-dxc.sh` and save the directory it prints. From your game
project, pass that directory to `amper export windows --release --dxc DIR` or
set `AMPER_DXC_DIR`. The flag takes precedence.

Distribute `dxcompiler.dll`, `dxil.dll` and the accompanying `LICENSE-LLVM.txt`,
`LICENSE-MIT.txt` and `LICENSE-MS.txt` beside `game.exe`. The exporter copies
all five from the verified x64 release. If you supply your own directory, use
matching DLLs from DXC v1.8.2502 or newer and include its licence files.
Without DXC the game uses Windows FXC.

On Windows, Auto tries Direct3D 12 first and uses Vulkan only if it finds no
compatible Direct3D 12 adapter. Set `WGPU_BACKEND=vulkan` to override Auto for
a launch. Save `"backend": "vulkan"` to keep using Vulkan. Explicit settings
take precedence over `WGPU_BACKEND`. The `amper:cache-init` line ends with
`backend_source=saved` for an explicit setting, `backend_source=environment`
when Auto uses `WGPU_BACKEND`, or `backend_source=default` for platform
selection, including automatic fallback.

## Shipping builds

New games include a shipping profile. With `--release`, the exporter uses
`--profile shipping` when available and falls back to `release` otherwise.
For an existing game, add this to the workspace root `Cargo.toml`:

```toml
[profile.shipping]
inherits = "release"
lto = "fat"
codegen-units = 1
strip = "symbols"
```

Fat link-time optimization and a single codegen unit take longer to build.
In one game, the Windows executable shrank from 100.3 MB to 67.9 MB and CPU
time per frame dropped by 5–8%. Results vary by game.

## Ship the licence notices

The exporter does not write a notices file. Build the profile you ship and collect the texts from the
engine checkout's script:

```sh
cargo build --profile shipping --locked --message-format=json | .amper/scripts/collect-notices > NOTICES.md
```

Starters link the checkout as `.amper`. In another project use the script's own path. It names every crate
whose text you still have to add by hand. Then follow
[Shipping a binary](https://github.com/alaarab/amper/blob/engine/docs/third-party.md#shipping-a-binary) for
fonts, art and SDK terms, and put the file beside the game.

## Reduce texture memory

Add the same flags to the editor's export preset or the desktop or web command.
They also work with a desktop `--from` executable. A prebuilt web site supplies
its own assets and cannot use these options.

- `--compress-textures` converts embedded PNG and JPEG material images in GLBs
  to KTX2, using BC7 sRGB for base colour and emission, BC7 linear for metallic,
  roughness and occlusion, and BC5 for normals. Images shared between incompatible
  slots stay unchanged. The exporter leaves GLBs declaring `EXT_meshopt_compression`
  or `KHR_meshopt_compression` intact to preserve compressed geometry offsets.
  The result is for Amper's importer.
- Repeat `--texture color:decals/east.png`, `--texture normal:decals/normal.png`
  or `--texture data:decals/orm.png` for loose PNG or JPEG files relative to
  the asset root. Use only for consumers that read KTX2 by content. A PNG-only
  reader such as a terrain heightmap loader still needs its original file.

Both options are lossy. Paths stay the same. Each converted texture includes
all mip levels through 1×1. Small or simple images may grow on disk. Devices
without BC support expand to RGBA on the CPU at reduced resolution. Check
detail on a fallback device before shipping.

The standard BC encoder already wraps each KTX2 mip in a zstd frame.
For smaller downloads, add `--recompress-textures` to either texture option
to try zstd level 10 on newly generated mips. This extra step preserves
the BC blocks exactly and leaves GPU memory use unchanged. In one 463-image
export it saved 89.6 MB and raised median CPU decode time across those
images from 2.34 to 6.57 seconds. Existing packs and KTX2 files stay unchanged.

## Pack size and unused data

By default export copies APAK and ZPAK files unchanged. Use
`--recompress-packs` to try zstd level 10 on model and mip frames.
In a 63-pack trial this saved 24.3 MB and increased median CPU load time
from 685 to 2,264 ms. Measure startup and streaming on your target devices.
Export keeps only smaller frames with identical decoded bytes and checks
the new pack with the runtime reader. Unsupported packs pass through. Generate
any distribution checksums from the finished package.

Add `--optimize-png` to shrink loose PNGs and PNGs embedded in GLB models.
The exporter compares decoded RGBA pixels and keeps the original if they
differ or the file would not shrink. It runs after `--compress-textures`,
`--texture` and `--strip-buffer-gaps`, skipping images converted to KTX2.
The report lists bytes saved in loose PNGs and GLBs separately. This adds
export time and is off by default. Animated PNGs, 16-bit images and images
over 16,777,216 pixels are left alone.

Use `--strip-buffer-gaps` to remove space outside GLB buffer views while
preserving four-byte alignment. Only smaller results are kept. GLBs declaring
extensions are skipped because extensions can address other buffer data.
The exporter keeps every authored mip. A custom preset or device can use
the top level even when a particular scene does not.

## Audio

`--audio-kbps 96` converts WAV clips to Ogg Vorbis with a nominal target of
96 kilobits per second. Add `--music audio/theme.ogg` for each existing
Vorbis track to re-encode above that average bitrate. The threshold includes
container overhead. Other Ogg files stay untouched. Choose a target supported
by the source sample rate and channel count. The encoder may reject very low
or high rates.

Amper detects the new content at the original path, including a `.wav` path.
Use this lossy option only with readers that detect formats by content.
Export keeps the original if encoding would increase size. Check loop points
and cue timing after encoding, especially on short effects.

## Read the asset report

The export log groups the staged asset tree by file kind and shows byte totals
and the three largest paths in each group. It lists files whose paths were
not found in shipped text assets or GLB JSON. The scan recognizes paths relative to the
referring file, the asset root or an `assets/` prefix. Dynamic names, paths in
code and binary references can appear unused. Review these candidates in the
game before adding an exact `--exclude-asset PATH`. Reporting never deletes
files. A prebuilt web site bypasses the asset pass.
