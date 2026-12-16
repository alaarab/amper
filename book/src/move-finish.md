# Move the finish

1. Run `amper new climb --template platformer`. Open `climb/tilemap.json`.
2. In the ground layer, change the four gold tiles on row 6 from ID 4 to
   ID 0. Change the tile at column 2 on row 9 from ID 0 to ID 4.
3. Run `cargo run` inside `climb`. Find the flag near the start. Collect
   the diamond and come back to land on the gold tile. Without a gold
   tile there is no flag and no way to deliver.
4. From the parent directory, run `amper new race --template multiplayer`.
   In `race/scenes/main.json`, set the finish translation to `[-10, 0, 2.5]`.
5. Run `cargo run` inside `race`. The star sits at X −8 and Z 3.
   Both versions limit each coordinate to −8 through 8 and round to the
   nearest integer. Halfway values round toward the larger integer.
   Reach the star's cell to win.
6. On Linux, run `amper export linux`. Copy the whole `build/linux`
   folder elsewhere. Keep `assets` beside `game`. Run `./game --headless`
   there and look for `First frame`.
