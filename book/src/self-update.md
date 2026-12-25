# Ship signed updates

`amper_update` lets a packaged desktop game update itself. The server offers a manifest that lists every file with its size and SHA-256, and the client downloads only the files that changed. Each file is checked against its hash, but the hash only proves the file matches the manifest. The signature proves the manifest came from you. Without it, anyone who takes over the update server, or its certificate, could ship a program to every player.

Your release key signs the version and the file list. The server can still fill in its certificate pins and region list when it serves the manifest, without holding the key.

1. Make a release key once, and keep its 32-byte seed off the update server, for example in your release machine's password store:

   ```rust
   let mut seed = [0u8; 32];
   getrandom::fill(&mut seed)?;
   let public = amper_update::Manifest::public_key(&seed);
   ```

2. Build the public key into the game as a constant, `const RELEASE_KEYS: &[[u8; 32]] = &[...]`. List the next key as well before you rotate to it, so older builds accept releases signed with either.

3. When you publish a build, copy it into the release directory's `files/` folder, which is where the server reads each file from. Then scan that folder, sign the manifest and write it at the top of the release directory:

   ```rust
   let mut manifest = amper_update::Manifest::scan(&release_dir.join("files"), "1.4.0", |_| false)?;
   manifest.sign(&seed);
   std::fs::write(release_dir.join("manifest.json"), manifest.to_json())?;
   ```

4. On the server, serve the release directory with `amper_update::Release` as before. It keeps the signature when it adds pins and regions.

5. In the game, parse what the server sent with `Manifest::parse_signed(&body, RELEASE_KEYS)` instead of `Manifest::parse`. It refuses a manifest that is unsigned, signed by another key, or changed after signing. Pass the result to `amper_update::plan` and `download` as before.

6. Use a separate release key for each game and each platform. The signature covers the version and the files, not which game or platform the build is for, so a key shared between platforms would let the server give one platform's signed build to another.

7. Keep the version moving forward yourself. An older release that you signed still verifies, so a server can offer it again. If that matters for your game, compare the signed `version` with the running build's before you call `plan` and refuse anything older. `version` is a string, so parse it as a semantic version first: compared as text, `1.10.0` sorts before `1.9.0`.

8. Test it: publish a build, edit one file hash in the served `manifest.json` and check that the game refuses the update.

## Continue a broken download

Use `Plan::bytes` as the progress total. Several paths with identical content need one
download and count once. Sum the sizes in `Plan::files` for the size of all files being installed.

Both download functions hold the install lock while writing or clearing staged files.
If another copy holds it, they return `io::ErrorKind::WouldBlock`. Check for updates
again after that copy finishes.

On a bad connection, `download` starts a large file again on every try. `download_resumable` keeps the bytes that arrived in the staging folder and gives your fetch function the byte to start at. Release files are named by their hash, so a part from an earlier try always fits.

```rust,ignore
amper_update::download_resumable(
    &install,
    &plan,
    &mut |entry, offset, out| {
        let path = amper_update::file_path(amper_update::PLATFORM, &entry.sha256);
        fetch_from(&server, pin, &path, offset, entry.size, out)
            .map(drop)
            .map_err(std::io::Error::other)
    },
    &mut |bytes| bar.add(bytes),
)?;
```

`fetch_from` is `amper_net::transport::fetch_from` for files on a game server. For a plain HTTPS host use `HttpSource::fetch_from(entry, offset, out)`. Call the function again after a failure, for example when the player presses Retry. The progress callback first receives the bytes that were already there, so the bar starts where it stopped. Call `cleanup` when the game starts, not between tries: it deletes the kept part.

The finished file is checked whole against its size and hash. If a continued file does not match, it is fetched once more from its first byte.

## Finish or repair an update at the start

Call `recover` at the top of `main`, before the game reads any of its files, opens a window or takes a lock:

```rust,ignore
match amper_update::recover(&install) {
    Ok(amper_update::Recovered::Undone) => log::warn!("the last update did not finish; the old version is back"),
    Ok(_) => {}
    // Another copy is updating the game right now: exit without a message.
    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
    // Files of two releases may be mixed: show the message and stop. The next start tries again.
    // The kind `InvalidData` means that it cannot be repaired, and the game has to be installed again.
    Err(error) => return Err(format!("could not repair the last update: {error}").into()),
}
```

`apply` writes a journal before it changes the first file and replaces the running program last, in one rename. If the process stops halfway, `recover` puts the old files back, or finishes the new release if every file was already in place. Without an unfinished update it only looks for one file.

A release can replace an installed file with a directory. For example, when `maps` becomes
`maps/one`, the updater saves the original file until it can finish the swap or restore it.

Windows cannot replace a program that runs. There `apply` leaves the new one beside it as `<name>.update-new`, and the old program and manifest stay until the game restarts:

1. `relaunch`, or `recover` at the next start, starts the new program under its waiting name. The old one exits.
2. `recover` in the new program waits up to a minute for the old one to close, takes its name and starts it with the same arguments.
3. If that fails, for example because a second copy of the game stays open, the old release comes back and starts. `apply` then refuses in that run, so a game that relaunches by itself does not go round in circles. A new program that never gets that far is tried once more at the next start, and then the old release comes back. `plan` then finds nothing to do for that release for a day, so the player keeps playing the old one. A newer release is offered as usual.

**Every game that updates itself has to make this call.** `plan` logs a warning once when the program that runs is part of the install and never called `recover`.

To go back to a release made with an engine that has no `recover`, build that version of the game again with the current engine and publish the new build. The old program does not know the waiting name.

A program that never calls `recover` is not left waiting: `apply` renames the running one away and puts the new one in its place, and a stop between those two renames leaves no program.

Windows can only rename a loaded library too. If a release changes a DLL that the program loads at its start, a stop between those two renames leaves the DLL missing, and the program cannot start to repair it. The game then has to be installed again. Load such a library on demand to avoid that.

`cleanup` also repairs an update that was cut short, but it never starts or ends a program, and it leaves a new program that waits alone. It is no replacement for `recover`.

`recover` can also start the game again when another copy finished the update in the meantime, or when it put back the file of the very program that runs.

Installing the game again over an unfinished update is safe: `recover` sees the other manifest and leaves the new files alone.

`apply` finds the running program by itself when it is inside the install directory. A launcher that updates another folder has no running program there, so its files are placed in the order of the manifest.

## Turn updates off for a test

Set `AMPER_NO_UPDATE=1` to keep the build that is running. `plan` then returns an empty plan, so the game reports its build as current, and `download` and `apply` fail without changing the install. An empty value or `0` leaves updates on. The [Windows boot check](windows-boot-check.md) sets the variable, so a staged build cannot update itself to the release the server still offers. A game that never calls `plan` needs its own check: read `amper_update::updates_off()`.
