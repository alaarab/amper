# Lobby race

1. Run `cargo run`. Two local guests join a QUIC match.
2. Hold WASD for mint Rin or IJKL for coral Kai. Reach the star first.
3. Press Enter after the result to race again.
4. Run `cargo run -- --headless` to check both clients enter the match. It draws no pixels.
5. Edit `src/rules.rs` to change native movement. The local browser race uses the movement in `index.html`. The court draws the predicted local position and replicated opponent.
