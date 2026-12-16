# Check starter content after an edit

1. Save the scene. Run `cargo run -- --headless` in the generated project.
2. If the error names `scenes/main.json`, restore the named entity and its
   translation. The platformer needs `spawn`, `pickup` and `hazard`. The race
   needs `finish`. The VR room needs `ball`, `mint` and `berry`.
3. In the platformer, keep a first layer in `tilemap.json` for the ground.
   You can clear its cells. Export replacement art as PNG. Keep each side at 2048 pixels or less. An opaque RGB
   background works without an alpha channel.
4. In the race, keep `water`, `island`, `field`, `stripe`, `rin` and `kai` in
   `assets/court.json`. Give each colour three integers from 0 to 255.
5. Run the check again. When it succeeds, run `cargo run` to play.
