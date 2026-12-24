# Third-party code

## Amper's own licence

Amper is dual licensed under either of MIT or Apache License, Version 2.0, at your option. The full texts are in
[LICENSE-MIT](../LICENSE-MIT) and [LICENSE-APACHE](../LICENSE-APACHE). Unless you explicitly state otherwise, any
contribution intentionally submitted for inclusion in Amper, as defined in the Apache-2.0 license, shall be dual
licensed as above, without any additional terms or conditions.

Registry crates and their licences are listed in [third-party-crates.md](third-party-crates.md), generated from
`Cargo.lock`. This page covers source ported into the repository and one crate whose manifest licence does not cover everything
it contains.

## Shipping a binary

1. Put the Amper licence you chose in the distribution. For MIT include the
   copyright and permission notice. For Apache include the full licence and
   preserve applicable attribution notices. Mark modified source files.
2. For games using the deterministic math, copy the entire Arm section below
   and the Sun notice here into the shipped credits or a bundled notices file.
   Keep them even when you choose Apache for Amper.
3. Check the licences of dependencies and assets actually shipped. The registry
   table lists licences only. Include their required texts and attributions,
   including the OFL files for bundled fonts and the full NVIDIA notice below
   for binaries containing FLIP.
4. For Steam builds, follow the runtime checklist below.

### Collecting notices

Run your actual game build with `--message-format=json`, for example
`cargo build --release --locked --message-format=json | scripts/collect-notices > NOTICES.md`.
Run the script from this checkout or use its absolute path. It collects top-level
licence files, common licence directories and notices from compiled crates, including build tools, and the
[math notices](third-party-math.md). Each text appears once and later crates point back to it. An engine crate
without its own copy gets the engine's licence. A crate that ships no file but offers Apache-2.0 is listed under
that licence with the standard text. For any other crate without a file, such as an MIT-only one, the script names
the crate and exits unsuccessfully: copy the notice from its repository.
Review the output before shipping. Add nested notices, assets and separately
distributed SDK terms, resolve missing texts, and remove unused build tools.

### Sun Microsystems notice

Copyright (C) 1993 by Sun Microsystems, Inc. All rights reserved.

Developed at SunPro, a Sun Microsystems, Inc. business.
Permission to use, copy, modify, and distribute this
software is freely granted, provided that this notice
is preserved.

## Steamworks SDK (`steamworks-sys`)

The `steam` feature of `amper_client` pulls in `steamworks` and `steamworks-sys` 0.13.0. The manifest of
`steamworks-sys` declares `MIT / Apache-2.0`, and the generated crate list repeats that. The crate also vendors
Valve's Steamworks SDK: the headers in `lib/steam/public/` and the prebuilt `steam_api` libraries in
`lib/steam/redistributable_bin/`. Those files are under Valve's terms: the `steamworks` README says the dual
licence covers the crate except the files in `steamworks-sys/lib/steam/`. A build with the `steam` feature links
and ships `steam_api`, so shipping it relies on the Steamworks SDK agreement. Builds without the feature contain
none of these files.

Check your signed distribution terms before shipping. Valve's
[SDK access agreement](https://partner.steamgames.com/documentation/sdk_access_agreement)
alone does not grant general redistribution rights. For authorized builds,
bundle the matching runtime from `redistributable_bin` where the loader can
find it (`steam_api64.dll` or `steam_api.dll` on Windows, `libsteam_api.so` on
Linux, `libsteam_api.dylib` on macOS). Follow Valve's
[integration guide](https://partner.steamgames.com/doc/sdk/api).
Leave out the development `steam_appid.txt`, SDK headers and import libraries.
Omit the SDK runtime entirely when Steam support is disabled.

## Opus decoder (`vendor/opus-decoder`)

A patched copy of `opus-decoder` 0.1.1, redistributed under Apache-2.0. It ports algorithms from libopus, so a
game that plays Opus also ships the notice in
[LICENSE-LIBOPUS](../vendor/opus-decoder/LICENSE-LIBOPUS). `scripts/collect-notices` includes both files.
[AMPER-PATCH.md](../vendor/opus-decoder/AMPER-PATCH.md) lists the changes.

## Deterministic math

The Rust routines in `crates/amper_core/src/det/glibc/` implement the corresponding
scalar x86-64 glibc results under round-to-nearest, ties-to-even. The Arm sources
come from optimized-routines commit `9a0d502`. The Sun sources come from
glibc 2.39, in `sysdeps/ieee754/flt-32/`. Their Sun Microsystems notices are
preserved in the Rust files.

| `det` function | Source files | License |
| --- | --- | --- |
| `sin` | Arm `math/sinf.c`, `math/sincosf.h`, `math/sincosf_data.c` | MIT |
| `cos` | Arm `math/cosf.c`, `math/sincosf.h`, `math/sincosf_data.c` | MIT |
| `tan` | glibc `s_tanf.c`, `k_tanf.c`. Arm `math/sincosf.h`, `math/sincosf_data.c` for the reduction. | Sun permissive notice and MIT |
| `acos` | glibc `e_acosf.c` | Sun permissive notice |
| `atan` | glibc `s_atanf.c` | Sun permissive notice |
| `atan2` | glibc `e_atan2f.c`, using the `atan` port | Sun permissive notice |
| `exp` | Arm `math/expf.c`, `math/exp2f_data.c` | MIT |
| `ln` | Arm `math/logf.c`, `math/logf_data.c` | MIT |

`asin` continues to use the existing `libm` dependency. glibc's `e_asinf.c`
includes Stephen L. Moshier's LGPL-licensed single-precision expansion.

## glibc version comparison

The relevant 2.35 and 2.39 scalar sources, coefficients and tables have the
same arithmetic. The x86-64 resolver selects the FMA variants of `sinf`,
`cosf`, `expf` and `logf` when both FMA and AVX2 are usable. Both releases
build these variants with `-mfma -mavx2`. The differences in the relevant
sources are copyright updates and optional section annotations for the trig
entry points. The shared float configuration and error code add helpers for
other routines. These source changes do not affect the nine results. Compiler
contraction remains relevant to parity between separately built libraries.

## Arm optimized-routines MIT license

Copyright (c) 1999-2022, Arm Limited.

Copyright (c) 2017-2024, Arm Limited.

Copyright (c) 2017-2026, Arm Limited.

Copyright (c) 2018-2024, Arm Limited.

Copyright (c) 2018-2026, Arm Limited.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Clipboard

Native text-field paste and copy use the [`arboard`](https://github.com/1Password/arboard)
crate (MIT OR Apache-2.0) as a dependency, built without image support
(`default-features = false`) and with `wayland-data-control`. It is not linked into
the web build, where the browser's clipboard reaches the hidden text input.

| Platform | Crates it adds |
| --- | --- |
| Linux | `wl-clipboard-rs`, `os_pipe` and `tree_magic_mini` (with `petgraph`, `fixedbitset`, `nom` 8, `hashbrown` 0.15 and `foldhash`). `x11rb` and the Wayland client crates were already in the tree. |
| Windows | `clipboard-win`, `error-code` |
| macOS | `objc2-app-kit` 0.3 |

## NVIDIA FLIP

`crates/amper_tools/src/golden/flip.rs` ports the CPU LDR-FLIP metric from
[NVIDIA FLIP](https://github.com/NVlabs/flip/blob/main/src/cpp/FLIP.h).

BSD 3-Clause License

Copyright (c) 2020-2025, NVIDIA CORPORATION & AFFILIATES. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this
   list of conditions and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.
3. Neither the name of the copyright holder nor the names of its
   contributors may be used to endorse or promote products derived from
   this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

## Fonts

The Inter font (`crates/amper_client/examples/assets/Inter-Regular.ttf`, also under `tests/golden/ui-kit/fonts/`) is
licensed under the SIL Open Font License 1.1; its notice sits beside each copy as `Inter-LICENSE`. Noto Sans Arabic
(`tests/golden/ui-kit/fonts/`) is under the same licence, with `NotoSans-LICENSE`.

The text tests use four subsets licensed under the SIL Open Font License 1.1.
Each notice includes the copyright and licence terms. See the
[fixture notes](../crates/amper_ui/src/text/fixtures/README.md) for modifications.

| Test font | Notice |
|---|---|
| Lato | [lato-LICENSE](../crates/amper_ui/src/text/fixtures/lato-LICENSE) |
| Noto Emoji | [notoemoji-LICENSE](../crates/amper_ui/src/text/fixtures/notoemoji-LICENSE) |
| Noto Sans Hebrew | [notosanshebrew-LICENSE](../crates/amper_ui/src/text/fixtures/notosanshebrew-LICENSE) |
| Noto Sans SC | [notosanssc-LICENSE](../crates/amper_ui/src/text/fixtures/notosanssc-LICENSE) |

## Alegreya Bold

The Amperhall startup wordmark uses Alegreya Bold. The font and its
[SIL Open Font License 1.1](../crates/amper_client/src/intro/Alegreya-OFL.txt)
are bundled with the atlas sources. Include this notice when distributing the font.
