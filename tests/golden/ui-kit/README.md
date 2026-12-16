# UI kit screenshot fixtures

The sample match exercises theme tokens, fragments, repeated ability slots, localized labels, Latin and Arabic shaping, wrapping, a minimap widget, cooldown sweeps, vitals, a shop with enabled and disabled buttons, tabular numbers, world bars and a ping. The Inter and Noto Sans Arabic files are OFL test fonts. The game supplies its own font files when it loads a screen.

From the worktree root, build the adapter and verify the lavapipe screenshots.

```sh
cargo build --offline -p amper_tools --features golden --bin amper
build_dir="${CARGO_TARGET_DIR:-target}"
"$build_dir/debug/amper" golden tests/golden/ui-kit --game "$build_dir/debug/amper" --out .scratch/ui-golden --backend lavapipe
```

To measure warmed CPU composition, including the world overlays, run the adapter's allocation probe. It updates the match timer each frame and counts allocations over 3,000 frames at each size after 300 warm-up frames.

```sh
cargo build --offline --release -p amper_tools --features golden --bin amper
build_dir="${CARGO_TARGET_DIR:-target}"
"$build_dir/release/amper" golden-render --bench tests/golden/ui-kit/hud-1920x1080.scene.json
"$build_dir/release/amper" golden-render --bench tests/golden/ui-kit/hud-1280x800.scene.json
```
