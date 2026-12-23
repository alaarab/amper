# Export size at 5097dde0

For issue 226, sum regular-file lengths under each selected asset root. Windows, Linux and built web
all use the same recursive copy in amper_tools/src/export/desktop.rs. Web builds two backends but
copies assets once. Web --from copies a complete site instead. Exclude launchers, executables,
embedded shaders, libraries, package marker and transport compression. These are input inventories,
not cross-compiled binaries. Editor roots are separate measurements. A–D are local game snapshots.

| Root | PNG | EXR | GLB | ZPAK | Ogg Vorbis | Shader JSON | Other | Total bytes |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| examples/assets |419528|0|0|0|0|0|148|419676|
| examples/editor |574894|0|0|0|0|720|15637|591251|
| tests/art/bobbin/export |0|0|88532|0|0|0|187|88719|
| A |44084|131|48232|0|0|0|2139126|2231573|
| B |8882|0|1554|8446|3576523|0|495065|4090470|
| C |0|0|0|18101959|0|0|0|18101959|
| D |0|0|0|0|67441|0|691719|759160|
| A with LFS sizes |88015239|262987|1209800344|0|0|0|2139126|1300217696|
| B with LFS sizes |16398862|0|112996|292147872|3576523|0|495065|312731318|

A and B have LFS pointers for all listed images and models. Copying pointers produces unusable assets.
The last rows substitute declared lengths. B's model objects were unavailable. GLB includes embedded
images. C's legacy packs split into 5505445 bytes of headers and model frames plus 12596514 bytes
of length-prefixed BC7 sRGB KTX2. Their mip payloads total 27963040 bytes before GPU allocation.

## Load paths

Export never invokes pack. The pack CLI defaults to a 1024 cap and TexturePacking::Bc7.
amper_assets/src/texture/bc.rs preserves authored BC, selects BC7 for color and data, BC5 for
normals and BC4 for scalar. Legacy uses BC1/3 for color and data. pack/mod.rs and texture/ktx.rs
use compression.rs (ruzstd Fastest) for the model and separate mips. This lossless layer comes
off before upload. Loose PNG and ordinary embedded PNG decode to RGBA8.

amper_client/src/shell/gpu.rs requests available BC support. amper_render/src/geometry.rs
checks the device in both streaming and direct uploads. A supported, block-aligned top level
stays compressed. An unaligned one expands to full RGBA8. Without BC (including Apple, mobile,
WebGL2 or WebGPU adapters lacking it), CPU decode skips the largest mip or downsamples a lone
level. Device limits can discard more levels.

For the High editor studio scene, count the shared Bobbin model once across three placements.
Its four 32×32 images have 16384 raw RGBA bytes at level zero. Run amper pack --report on
tests/art/bobbin/export/bobbin.glb with default and --color-encoding rgba8. Sum the six KTX2
level uncompressed lengths per image. RGBA8 uses 21840 bytes, BC7 5568, and fallback RGBA8
from 16×16 down uses 5456. These are texture payloads, excluding driver padding, render targets
and unrelated allocations. Comparing read_zpak and to_rgba8_full against packed RGBA8 gave
zero RMS and max error over 16384 base channel values. This simple art does not predict other art.

Audio copies unchanged. Native Kira/Symphonia supports PCM WAV, Vorbis, FLAC and MP3.
Browser banks enable PCM WAV and Ogg Vorbis. For each set, preload bytes, create one nonstreaming
cue per clip and time Audio::load_bank_with in a fresh headless mixer (arm64 macOS release,
one warmup then median of five, including JSON and install). B's 151 mono 48 kHz clips took
30.35 ms and Audio::sample_bytes reported 39749836 bytes. D's eight mono 22050 Hz clips took
3.43 ms and 1432892 bytes. Native eager decode shares decoders on up to four workers. Browser
decode is single-threaded. Streaming music defers work. No WAV, FLAC or MP3 files occurred.

## Ranked options

1. Opt-in exact exclusions for unused files or directories. Skip 43902 bytes of build scripts
   in A or 88532 bytes of source beside an already referenced Bobbin pack. Less copying, no
   load or quality cost. Removing a referenced path would break the game.
2. Opt into pack and update references. Bobbin GLB 88532 bytes becomes 29759 BC7 or 30038
   RGBA8. Debug packing alone took 15.07 or 9.18 ms respectively. BC can lose detail and
   costs CPU and resolution on fallback as above. Preserve loose assets by default.
3. Enable HTTP compression at deployment. Per-file zlib level 9 estimates 3643964 Vorbis
   bytes become 3532045 before HTTP framing. Server encoding and browser inflation cost CPU.
   PCM and GPU paths stay identical. Hosts can keep serving original files.

## Exclusion results

Using the desktop --from path with a stand-in executable, compare every file in the exported
assets folder to the input by relative path and byte content. Both Windows and Linux produced
the same results. All retained files matched, including every audio clip. The game snapshots
here contain the LFS pointers above. These are packaging checks and do not validate references.

| Selected input | Omitted | Before (bytes) | After (bytes) |
|---|---|---:|---:|
| A | four UI build scripts | 2231573 | 2187671 |
| B | audio Rust source | 4090470 | 4074910 |
| Bobbin GLB beside its BC7 pack | GLB | 118291 | 29759 |

The last case assumes the game already uses the pack. Exclusion alone changes neither GPU
allocation nor decoded audio memory. See the [export guide](../book/src/export-desktop.md).

## 0.3.5 export measurements

On shared Linux hardware, clone A at f3f209dc and B at 84ff0afa under
ignored scratch and restore HEAD LFS objects under assets. Run Linux export
with a stand-in executable. Count regular files under the packaged asset
root, excluding the executable and transport compression. Timings are one
wall-clock pass including staging, with dev builds and opt-level 3 for
amper_assets, png and ruzstd. Queue time is excluded. These are separate
trials against original inputs, with texture measurements at 97497861 and
pack measurements at d9dcc59e.

| Input | Original bytes | BC trial | BC seconds | Pack and gap trial |
|---|---:|---:|---:|---:|
| examples/assets | 419,676 | 273,434 | 0.762 | 419,676 |
| Bobbin export | 88,719 | 89,935 | 0.026 | 88,719 |
| A | 1,300,217,696 | 1,219,038,632 | 331.731 | 1,300,217,696 |
| B | 312,731,318 | 312,731,318 | 0.220 | 286,063,052 |

For the BC trial use `--compress-textures`. In examples/assets select all
11 loose PNGs with `--texture`, normal for normal.png, data for orm.png
and color otherwise. Leave the games' loose images alone because the export
cannot infer their readers. A's 371 GLBs went from 1,209,800,344 to
1,128,621,280 bytes. All 463 converted images in 64 files are block-aligned.
Their full-resolution RGBA payloads sum to 3,945,791,488 bytes. The KTX2
level index gives 1,315,276,176 GPU bytes including all BC mips. This
inventory does not imply simultaneous residency. In the High editor studio
scene the shared Bobbin model has 16,384 base RGBA bytes before and 5,568
BC bytes after, or 5,456 RGBA bytes on the half-resolution CPU path.
These figures exclude driver padding. Its GLB grew from 88,532 to 89,748.

The second trial used `--strip-buffer-gaps` and the original automatic zstd
level 10 pass at d9dcc59e. This historical default was removed after review.
No GLB savings appeared. B's 64 packs fell from 292,147,872 to 265,479,606
bytes in 50.136 seconds including the rest of the asset tree. The three
engine version fixtures fell from 5,079 to 3,940 bytes. Export compares
each candidate frame after inflation, checks the rebuilt pack through
`read_zpak` and retains originals on failure. B has one input with a settle
event at frame 11 past the clip end at 10. Its bytes were preserved.
No authored mip can be discarded across arbitrary game presets.

For the 63 readable packs compare three paired passes of `read_zpak` on
memory buffers, original first. Median total time rose from 788 ms to
2,498 ms for the same 310,390,656 decoded texture bytes. This includes
model parsing. The 26,668,266-byte saving costs substantial CPU on this
host. Test load latency before distributing a large pack library.

Compare base mip RGBA8 values after importing original and exported GLBs
and expanding BC with `to_rgba8_full`. PSNR across all four channels
(peak 255) for one character's colour textures was 54.02 dB at 2048²,
50.21 dB at 1024² and 47.74 dB at 512². These samples measure a single
model's authored detail levels.

### Audio and reporting

Neither examples/assets nor A has WAV or Ogg clips. B's 151 Vorbis clips
remain 3,576,523 bytes with `--audio-kbps 48` alone. For a separate encoder
trial copy its largest clip as music.ogg and explicitly select it with
`--music music.ogg`. This exercises music conversion on a real clip without
assuming that the game uses it as music. Selecting just this clip would
bring the audio total to 3,539,213 bytes. Also export a generated ten-second
mono 440 Hz PCM16 WAV. Use a dev build at 846de432 and time Kira's
`StaticSoundData::from_cursor` with preloaded bytes, one warmup and the
median of five decodes. Both clips remain at 48 kHz.

| Input | Before bytes | After bytes | Before ms | After ms | Frames before and after |
|---|---:|---:|---:|---:|---:|
| WAV | 960,044 | 37,596 | 34.80 | 96.07 | 480,000 |
| Selected Vorbis | 57,170 | 19,860 | 30.70 | 26.53 | 102,987 |

The bank test starts a headless voice using the original WAV path and
checks non-silent decoded samples. This does not measure speaker output.
The asset report reads the staged tree after conversion and adds zero
package bytes. Its reference scan is advisory.

### Review of the pack default and texture supercompression

Default exports now preserve pack bytes. Use `--recompress-packs` to opt
in. All 4,764 original frames in the 63 readable B packs had a 128 KiB
window, checksum and no dictionary. Retest level 10 with a 128 KiB window
cap, smaller windows permitted for short inputs, long-distance matching
off, and the original checksum, dictionary and content-size policy.
The engine still decodes exactly the same model and mip frame contents.

Three paired memory-buffer passes of `read_zpak` on the same host and build
as above, in column order, took the following times in ms.

| Pass | Original | Capped level 10 | Earlier level 10 |
|---|---:|---:|---:|
| 1 | 665 | 2,267 | 2,293 |
| 2 | 685 | 2,264 | 2,205 |
| 3 | 783 | 2,147 | 2,317 |
| Median | 685 | 2,264 | 2,293 |

The 5% limit was 720 ms. Matching frame settings did little to close the
gap. Counting zstd literal section headers explains why the decoder has
more work. Huffman-coded literals grew from 622,565 to 210,198,308 decoded
bytes (201,157,936 with the earlier level 10 pass). The number of match
sequences also grew from 10,977,340 to 12,936,046. These counts show the
change in entropy decoding work without isolating its exact CPU share.

The 63 pack files total 284,308,356 bytes before and 259,974,035 after.
GPU texture payload stays at 310,390,656 bytes. Leaving the invalid pack and
other files untouched gives 312,731,318 → 288,396,997 bytes for B's whole
tree. The texture options alone leave B unchanged because its GLBs have
no eligible embedded images and existing packs bypass those options.

A's BC textures already used KTX2 supercompression scheme 2 in all
463 images and 5,145 mip frames. The same KTX2 decoder handles embedded
GLB images and pack textures. No runtime change was required. Adding
`--recompress-textures` to `--compress-textures` applies the capped level
10 pass to the new KTX2 frames. In a second complete export the GLB total
went from 1,128,621,280 to 1,039,007,960 bytes and the asset tree from
1,219,038,632 to 1,129,425,312. The additional saving is 89,613,320 bytes.

Extract the 463 KTX2 images from A's standard BC export, apply the same
second pass, and compare every mip using `Ktx2::read_mip`. All 5,145 mips
matched, totaling 1,315,276,176 GPU bytes in each version. The KTX2 files
themselves sum to 918,244,033 → 828,630,827 bytes before GLB padding and
index changes. Time all mip reads from resident buffers, original first,
excluding file I/O, scene parsing and upload. Paired totals in seconds
were 2.296 → 6.580, 2.387 → 6.571 and 2.342 → 5.847. The median rose
from 2.342 to 6.571 seconds across the inventory. Both recompression
options are off unless requested.

## 0.3.5 model inventory for #226

At engine 9766e72a, clone the local game snapshots without checkout under ignored scratch,
restore their origin URLs, install LFS locally in each clone and fetch HEAD under assets.
Count only GLB and ZPAK under assets, excluding source art. The real files reproduce the
declared totals above.

| Game | Snapshot | GLB | ZPAK | Model bytes |
|---|---|---:|---:|---:|
| A | f3f209dc | 371 | 0 | 1,209,800,344 |
| B | 84ff0afa | 12 | 64 | 292,260,868 |

All 447 SHA-256 digests matched LFS. Split GLB by distinct non-overlapping buffer views
referenced by primitives, skins, animations and images. Split legacy ZPAK v1 at its
16-byte header, inflate the model frame and walk length-prefixed arrays. Keep KTX2
lengths and headers with the textures. All figures below are bytes.

| Payload | Game A GLB | Game B GLB | Game B ZPAK after model inflation |
|---|---:|---:|---:|
| Position f32×3 |17,347,332|31,236|16,522,704|
| Normal f32×3, packed oct i16×2 |17,347,332|31,236|5,507,568|
| Tangent f32×4, packed oct i16×2 with sign bit |22,030,272|0|5,507,568|
| UV0 f32×2, packed unorm16×2 |11,416,624|6,840|5,507,568|
| Colour unorm16×4, packed unorm8×4 |297,872|0|148,936|
| Weights f32×4, packed unorm8×4 |18,078,032|0|5,507,568|
| Joints u8×4 |4,519,508|0|5,507,568|
| Indices u16 |5,156,268|11,040|4,946,808|
| Morph targets, UV1 |0|0|0|
| Inverse binds f32×16 |116,480|0|in metadata|
| Key times f32 |69,420|0|implicit|
| Rotation f32×4 |28,042,368|0|14,034,160|
| Translation f32×3 |20,948,196|0|310,848|
| Scale f32×3 |20,857,620|0|0|
| JSON, framing, padding, unreferenced data |44,151,094|32,644|1,653,340|
| Embedded images |999,421,926 PNG|0|252,761,643 KTX2 on disk|

Game B's 1,376,892 fixed 32-byte vertices include slots even without skinning.
The 65,154,636 decoded model bytes occupy 39,385,205 on disk plus 1,024 header
bytes. Adding KTX2 gives 292,147,872. Individual compressed attribute sizes cannot
be recovered from a shared frame. KTX2 splits into BC7 sRGB 109,750,214, BC7 linear
96,399,468 and BC5 46,611,961. Mip blocks expand to 318,080,400 bytes. Current
APAK v3 writes a ruzstd Fastest model frame and independent zstd mip frames
(see amper_assets/src/pack, compression.rs and texture/ktx.rs). Export copies both
formats verbatim. File extensions hide most texture bytes in both games.

### Animation

Game A has 63,766 channels per transform component. Comparing every output vector's
bytes with the first finds 2,309 constant rotations, 1,592 translations and 2,325
scales. There are 190,689 LINEAR and 609 STEP channels. Using (keys − 1) / time span,
190,740 run at 30 keys/s and 186 each at 8.18, 8.57 and 10.91. Count shared time
views once. No orphan samplers or non-joint targets. Four unreferenced accessors
in pickleweezle occupy 1,268 bytes. The importer validates scale and uses its
end time but discards scale values, so deleting channels could change duration.
Game use of individual clips is unknown.

Game B has 874 packed clips at 30 Hz. Rotation and translation respectively have
30,146 and 884 sampled tracks, 23,121 and 24 explicit constants, and 150 and
52,509 absent slots. No sampled array repeats a single bit-identical value throughout.
No scale or morph tracks survive packing. The loose GLBs have no animations.

### Five largest files overall

All are under Game A assets/units in directories matching the stem.

| File | Bytes | Dominant embedded PNG bytes |
|---|---:|---:|
| sniper977.glb |28,678,152|17,931,355|
| sniper977_accursed.glb |28,465,996|17,662,554|
| mindarchon.glb |28,189,620|17,429,038|
| euryale_khaos.glb |27,587,224|18,221,697|
| greydiviner.glb |27,355,640|17,527,201|

Game B's largest, mindarchon-0a4bc8208d372979.zpak, similarly spends
6,734,409 of 8,724,786 bytes on KTX2.

### Ranked download changes

These are independent trials against the original files. No default changes.
Do not add the savings for two encodings of the same GLB. Timings are single
arm64 macOS passes over memory buffers, excluding I/O, rendering and upload.

1. **Optimize embedded PNGs offline during opt-in GLB export.** Saves
   232,401,188 bytes on Game A (1,209,800,344 → 977,399,156) and zero on Game B.
   All 463 distinct PNGs across 64 GLBs shrank, saving 232,400,953 bytes before
   alignment. The aligned BIN chunks saved 232,400,952 and JSON saved 236.
   Use oxipng 10.2.1 (MIT) at -o 1, without stripping metadata or changing hidden
   RGB intentionally. Extract images by buffer view, keep the smaller encoding,
   align each view to four bytes and update lengths and offsets. Preserve other
   JSON bytes and re-pad the JSON chunk. Verify that updated views still select
   the expected bytes. All non-image views matched
   exactly, including animation. Decode original and optimized RGB8/RGBA8 PNGs
   to RGBA8 with libpng and compare all 3,945,791,488 output bytes. Maximum
   channel error was zero. Decode CPU time was 9.70 → 8.05 s in file pairs,
   original first. The runtime still uses its existing PNG decoder. Treat these
   timings as a proxy. Engine load times remain unmeasured.
2. **Offer precompressed GLBs for negotiated download.** Per-file libzstd 1.6.0
   level 10 saves 143,480,465 bytes on Game A and 77,501 on Game B. The GLBs
   become 1,066,319,879 and 35,495 bytes respectively. Use an offline encoder
   (BSD-3-Clause), serve only to clients supporting the encoding and retain
   originals for others. This reduces wire bytes on uncompressed routes only.
   Inflation before import took 293 ms and 0.25 ms respectively with Python
   compression.zstd. Every inflated GLB matched byte for byte, so no image or
   motion error. Check client support and existing CDN compression first.
3. **Recompress packed frames offline.** Saves zero on Game A and an estimated
   27,403,109 bytes on Game B, including 6,042,779 from model frames and
   21,360,330 from KTX2 mips. Re-encode each decoded frame independently
   with the same level 10 encoder and keep the smaller of old and new.
   This estimates payload changes before any alignment adjustments. Rewrite
   lengths and mip offsets. All decoded frames matched byte for byte, preserving
   BC blocks and motion with zero additional error. Model inflation took
   86 → 97 ms and mip inflation 324 → 708 ms with libzstd. Benchmark ruzstd
   and validate its window and streaming limits before shipping. This needs
   the same new offline dependency but no new runtime codec.

For 0.3.5 the owner decision is whether to allow the new MIT-licensed oxipng
export dependency behind an explicit option. The first choice gives the largest
measured saving without changing runtime formats. No engine changes were made.

## Lossless PNG optimization

Use `amper export linux --optimize-png` to reduce loose PNG files and PNG
images stored in GLB buffer views. The default export leaves them alone.
After texture conversion and gap removal, the exporter tries oxipng preset
1 with up to four workers. Fixed search effort and a limit of 16,777,216
pixels per image keep the work predictable. Animated and 16-bit PNGs are
skipped. The exporter compares decoded RGBA values and dimensions, keeps
only smaller images and checks that the repacked GLB also shrinks. Its
report counts net bytes saved separately for GLBs and loose PNGs.

A single Linux export of Game A's 1,171 asset files used the same prebuilt
executable with `--from` in both runs. Times include copying and reporting,
excluding compilation and queue time. The dev build used optimization level
3 for oxipng, png and amper_assets. Both runs used normal priority.

| Export | Asset bytes | Wall time |
|---|---:|---:|
| Default | 1,300,217,696 | 5.03 s |
| `--optimize-png` | 1,044,347,833 | 666.23 s |

The four-worker run saved 255,869,863 bytes (19.7%), including 232,402,804
in GLBs and 23,467,059 in loose PNGs.
