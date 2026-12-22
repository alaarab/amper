# Faster CELT transform

opus-decoder 0.1.1 from crates.io, with three changes:

1. The inverse MDCT computed its FFT as a direct sum, calling `sin_cos` for
   every pair of points. `ForwardFft` in `src/celt/kiss_fft.rs` is a planned
   mixed-radix transform. Output can differ from 0.1.1 by a step or two of
   16-bit rounding. The direct sum used an `f32` pi, so the new output is
   closer to libopus.
2. The decoder no longer tries to append debug records to a log file while it
   decodes, nor carries the paths it used. This does not change its output.
3. The collapse mask in `src/celt/vq.rs` is 32 bits wide, as in libopus. It was
   8, and a band split into 16 blocks overflowed it: a panic with overflow
   checks, a wrong mask without.

The benchmark manifest entry and its development dependency were dropped.

Amper depends on this directory by path, so a game that takes Amper from Git
needs no `[patch]` entry.

## Checking a change

`cargo test -p opus-decoder` compares the transform with the direct sum. For
the twelve RFC 8251 vectors, unpack `opus_testvectors-rfc8251.tar.gz` from
opus-codec.org, enter the unpacked directory and write its manifest:

```sh
for i in $(seq -w 1 12); do echo "testvector$i testvector$i.bit testvector$i.dec 48000 2"; done > vectors.txt
export OPUS_TESTVECTORS_DIR=$PWD
```

Then run every ignored test from the Amper checkout. All twelve vectors pass.

```sh
cargo test --release -p opus-decoder -- --ignored
```

## Licence

The published crate declares `MIT OR Apache-2.0` and contains no licence file.
Amper redistributes it under Apache-2.0, in [LICENSE-APACHE](LICENSE-APACHE).
It ports algorithms from libopus, whose notice is in
[LICENSE-LIBOPUS](LICENSE-LIBOPUS).

When upstream releases an equivalent transform, return `amper_audio` to the
registry version, remove the workspace member and this directory, refresh
`Cargo.lock` and regenerate the third-party list.
