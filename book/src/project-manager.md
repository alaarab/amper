# Start a project

1. Build the editor with `cargo build -p amper_tools --bin amper`. Run
   `target/debug/amper editor` from the checkout. Add the binary directory
   to your path to use `amper` from other folders.
2. Choose **Settings** to set your default parent folder and renderer tier.
   Choose **Create**. Enter a name, choose a parent folder and pick a starter.
   Amper creates a new folder under the parent. Existing folders stay untouched.
3. Select a project and press Enter or double-click to edit it.
   The manager tries `main.json` first, then the first valid scene in path order.
   To choose another scene, run `amper editor project.json levels/one.json`
   from the project folder.
4. Open the new folder in a terminal. Read `README.md` and run `cargo run`.
   Run `cargo run -- --headless` to check the project without opening a window.
   The blank, third-person and top-down starters step the game once without a GPU.
   The platformer builds its drawing commands. The race connects both clients.
   Only VR draws pixels in this check. In the first three, add
   `--screenshot frame.png` in place of `--headless` to draw and save a frame.
   Cargo finds the engine through a local link. See [Share a starter](share-starter.md)
   to set up a second machine.
5. Use **Import** for a folder containing `project.json`. Use **Scan** for a
   collection. It skips hidden folders, symbolic links, build outputs and
   `node_modules`. Filter by name or path. Star a project to pin it.
   **Edit label** changes its name in your library. Remove leaves all files on disk.

## Create from the terminal

1. Run `amper new Orbit --template third-person --renderer high`.
   Add `--folder ./projects` to choose the parent. The defaults are
   `blank`, `medium` and the current folder.
2. Pick `blank` for an empty scene. In `third-person` and `top-down`, use
   WASD to reach the beacon. Edit the transforms in `scenes/main.json`
   and run again. Low uses unlit cubes, medium adds lighting and high adds shadows.
3. Pick `platformer` to jump between tiles. Edit `tilemap.json` to change
   the level. Move the spawn node in the scene to set the start position.
   One scene unit spans a tile. This needs the Amper 2D and physics crates.
4. Pick `multiplayer` to run two guests through the local reference lobby
   and a QUIC match. Move the finish node in the XZ plane to change the goal.
   The match clamps X and Z to the range from −8 to 8 and rounds to the nearest cell.
   No account or remote service is needed.
5. Pick `vr` for the OpenXR grab demo. It needs the XR and physics crates.
   Headless mode uses a GPU and two simulated eyes. A headset is optional for this check.
   Move the ball node to change its starting position. The renderer tier
   sets the XR preset, platformer antialiasing and terminal redraw rate.

Use a square RGB or RGBA `thumbnail.png` in the project folder for a custom
preview. Keep each side at most 512 pixels and the file under 1 MiB.
