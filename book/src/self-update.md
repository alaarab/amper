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
    // Files of two releases may be mixed: show the message and stop. The next start tries again.
    // The kind `InvalidData` means that it cannot be repaired, and the game has to be installed again.
    Err(error) => return Err(format!("could not repair the last update: {error}").into()),
}
```

`apply` writes a journal before it changes the first file and replaces the running program last, in one rename. If the process stops halfway, `recover` puts the old files back, or finishes the new release if every file was already in place. Without an unfinished update it only looks for one file.

Windows cannot replace a program that runs. There `apply` leaves the new one beside it as `<name>.update-new`, and the old program and manifest stay until the game restarts:

1. `relaunch`, or `recover` at the next start, starts the new program under its waiting name. The old one exits.
2. `recover` in the new program waits up to a minute for the old one to close, takes its name and starts it with the same arguments.
3. If that fails, the old release comes back. A new program that never gets that far is tried once more at the next start, and then the old release comes back.

`cleanup` calls `recover` as well. That is too late if your game runs `cleanup` on its update thread while it loads.

`apply` finds the running program by itself when it is inside the install directory. A launcher that updates another folder has no running program there, so its files are placed in the order of the manifest.

## Turn updates off for a test

Set `AMPER_NO_UPDATE=1` to keep the build that is running. `plan` then returns an empty plan, so the game reports its build as current, and `download` and `apply` fail without changing the install. An empty value or `0` leaves updates on. The [Windows boot check](windows-boot-check.md) sets the variable, so a staged build cannot update itself to the release the server still offers. A game that never calls `plan` needs its own check: read `amper_update::updates_off()`.
