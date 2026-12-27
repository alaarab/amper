# amper fuzzers

cargo-fuzz targets for the main parsers of untrusted input: network packets, tickets, saves, textures, models, asset files, scenes and prefabs, update manifests and side files. Transport framing, terrain streams, UI and audio data have no target yet. See the book page [Fuzz the parsers](../book/src/fuzzing.md) for setup and use.

```sh
cargo +nightly fuzz run -O <target> -- -max_total_time=600 -rss_limit_mb=2048 -timeout=10
```

Targets: `net`, `ticket`, `save`, `texture`, `model`, `asset_json`, `scene`, `update`. Run `./seed.sh` to copy starting inputs into `corpus/<target>/`; crash inputs land in `artifacts/<target>/`. Both folders are ignored by git.
