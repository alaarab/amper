# Share a starter

1. Create a project with the manager or `amper new`. Run `cargo check`
   in the new folder. Commit the project, including `Cargo.lock`.
   Leave the ignored `.amper` directory link out of Git.
2. `starter.json` records the engine revision the project was made with, and
   `Cargo.toml` names the exact engine version. Cargo refuses to build against
   a checkout of another version. Within one version, linking prints a note
   when the checkout is at another revision.
3. On the second machine, check out the recorded revision and build the
   editor. Set `AMPER_ENGINE` to the checkout folder if you moved it after
   building the editor. To switch checkouts, remove the old `.amper` link first.
   On Windows, enable Developer Mode to allow directory symlinks.
4. Import the project and open it in the manager. It creates the local
   `.amper` link to the checkout. Run `cargo run` from the project folder.
5. On a CI worker without the manager, set `AMPER_ENGINE` to the absolute
   checkout path. Run `amper new --link .` from the project. Without the CLI, run `ln -s "$AMPER_ENGINE" .amper` in the project.
   On Windows use `cmd /c mklink /J .amper "%AMPER_ENGINE%"` from Command Prompt.
   Run `cargo check --locked`.

## Move to a newer engine

1. Check out the new engine version in your engine folder. Rebuild the editor.
2. Change every `=` version of the Amper crates in `Cargo.toml` to the new one.
   Run `cargo check`, which updates `Cargo.lock`, and test the game.
3. Put the output of `git rev-parse HEAD` from the engine folder in
   `"revision"` in `starter.json`.

## Repair an older starter

Starters made before 0.3.23 lack the engine's `wgpu-hal` patch and do not
compile against 0.3.15 or newer. Add this to their `Cargo.toml`:

```toml
[patch.crates-io]
wgpu-hal = { path = ".amper/vendor/wgpu-hal" }
```

## Check edits in the workspace

1. Key a property in F8. Close the timeline and rename its entity or a
   parent folder in the tree. Reopen F8 to see the new path. Undo the rename
   in the scene to restore both paths. Save the scene after the change.
2. Look for a question mark beside any track that cannot find its target.
   Other tracks still play. Restore the missing entity or field and reopen
   F8 to reconnect the track.
3. In the script editor, place the cursor on a word or select text.
   Press Ctrl+F for the next match or Ctrl+Shift+F for the previous one.
   Insert a line above a breakpoint. Undo and redo to check its condition
   follows the statement.
4. In XY, drag a point and return to the starting pixel. Release to keep
   its original position, even if it started between grid lines.
