# Check a close race

1. Run `amper new race --template multiplayer` and enter the `race` folder.
2. Set the finish translation in `scenes/main.json` to `[0, 0, 0]`.
3. Run `cargo run`. Hold D for Rin and J for Kai to move toward the star.
4. Run `cargo test catch_up_preserves_first_arrival` for an exact replay.
   The test moves both players for 49 ticks before reading the result.
   Rin reaches the centre cell on tick 48. Kai enters on tick 49.
   Delay Rin by one tick and the result becomes a draw.

The server checks the finish 60 times a second. A slow frame can show both
players inside the star even when one arrived first. The server keeps each
player's first arrival tick so the earlier arrival still wins.

The browser runs a local race. It checks the finish after each movement
tick too. If you change movement in `src/rules.rs`, update `index.html`
separately.
