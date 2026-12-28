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
If the original differs from the previous release or its hash is unavailable, finishing the
swap moves it to `maps.update-kept`. If that name is taken, the updater tries
`maps.1.update-kept` and then higher numbers.

The other way round, a file can replace a directory. Files that a player put into that directory are then moved to `<name>.update-kept` beside it, for example `maps.update-kept`. The updater never deletes them. The log says where they are.

For a file the new release drops, the updater compares its contents with the previous release
before removing it. A changed or unreadable file stays. Recovery repeats this check after an interruption.
An older journal without the original hash leaves the file in place. When rolling back a new file,
recovery removes it only if it still matches the update. When restoring a previous file, it moves
any intervening edit to a free `.update-kept` name first. If the updater cannot move a directory with
player files to a free backup name, it keeps the directory and retries on the next start.

On Linux and macOS, programs and scripts in a release can be started after the update. The updater knows them by their first bytes (ELF, Mach-O or `#!`), because the manifest does not say which files are programs.

Keep the name of the game's program from release to release. `apply` refuses a release that drops the program that runs. In an install without an applied manifest, such as one copied from an archive, it can only guess: it refuses when no program of the release is beside the one that runs. If another program of the release is there, it cannot tell the game from a launcher and goes on.

Windows cannot replace a program that runs. There `apply` leaves the new one beside it as `<name>.update-new`, and the old program and manifest stay until the game restarts:

1. `relaunch`, or `recover` at the next start, starts the new program under its waiting name. The old one exits.
2. `recover` in the new program waits up to a minute for the old one to close, takes its name and starts it with the same arguments.
3. If that fails, for example because a second copy of the game stays open, the old release comes back and starts. For the rest of that run, `apply` refuses to update the install containing the running program so it cannot get stuck relaunching. Other installs can still update. A new program that never gets that far is tried once more at the next start, and then the old release comes back. `plan` then finds nothing to do for that release for a day, so the player keeps playing the old one. A newer release is offered as usual.

If a second copy of the game calls `apply` for a release that already waits, it gets an error and the update stays ready. Ask the player to close every copy and start the game again.

**Every game that updates itself has to make this call.** `plan` logs a warning once when the program that runs is part of the install and never called `recover`.

To go back to a release made with an engine that has no `recover`, build that version of the game again with the current engine and publish the new build. The old program does not know the waiting name.

A program that never calls `recover` is not left waiting: `apply` renames the running one away and puts the new one in its place, and a stop between those two renames leaves no program.

Windows can only rename a loaded library too. If a release changes a DLL that the program loads at its start, a stop between those two renames leaves the DLL missing, and the program cannot start to repair it. The game then has to be installed again. Load such a library on demand to avoid that.

`cleanup` also repairs an update that was cut short, but it never starts or ends a program, and it leaves a new program that waits alone. It is no replacement for `recover`.

`recover` can also start the game again when another copy finished the update in the meantime, or when it put back the file of the very program that runs.

Installing the game again over an unfinished update is safe: `recover` sees the other manifest and leaves the new files alone.

`apply` finds the running program by itself when it is inside the install directory. A launcher that updates another folder has no running program there, so its files are placed in the order of the manifest.

## Publish a small file beside the release

A list of servers or a message of the day changes more often than the build. `SideFile` signs such a file with the release key, and the game gets it only when the signature is good. It lies in the release directory as `side/<name>`, and the manifest does not list it. A game that does not ask for it notices nothing.

Name the file the same way in the publish and in the game. The first part says which game, platform and channel the file is for, and the second is the file's name. Both are signed. So one key can sign for several releases, and none of them takes the file of another.

When you publish, read the seed the way you do for `Manifest::sign` and never pass it on a command line:

```rust,ignore
let servers = amper_update::SideFile::new("my-game/windows/stable", "servers.json")?;
let signed = servers.sign(counter, &std::fs::read("servers.json")?, &seed)?;
std::fs::create_dir_all(release_dir.join("side"))?;
std::fs::write(release_dir.join(servers.path()), signed)?;
```

`counter` is a whole number that you raise with every change. Keep it with your publish script. The game refuses a lower number, and also the same number with other content. So a counter that jumped too far by mistake cannot be lowered again. The signed file can have up to 1 MiB (`MAX_SIDE_FILE`).

In the game, turn on the crate's `http` feature (`amper_update = { ..., features = ["http"] }`). Read the copy you stored, then ask for the file away from the main thread:

```rust,ignore
use amper_update::{SideAnswer, SideFile, http::HttpSource};

let release = format!("my-game/{}/stable", amper_update::PLATFORM);
let servers = SideFile::new(&release, "servers.json")?;
// The stored file is checked like any other. SHIPPED is a signed copy built into the game.
let stored = match std::fs::read(&stored_file) {
    Ok(bytes) => bytes,
    Err(error) if error.kind() == std::io::ErrorKind::NotFound => SHIPPED.to_vec(),
    // It may be there and newer: do not replace it on this start.
    Err(error) => return Err(error),
};
let mut current = None;
for bytes in [&stored[..], SHIPPED] {
    if let SideAnswer::New(copy) = servers.check(bytes, RELEASE_KEYS, current.as_ref()) {
        current = Some(copy);
    }
}
match HttpSource::for_game("my-game").side_file(&servers, RELEASE_KEYS, current.as_ref()) {
    SideAnswer::New(copy) => {
        // Rename over the old copy, so that a stop halfway leaves one of the two whole.
        std::fs::write(&temporary_file, &copy.signed)?;
        std::fs::rename(&temporary_file, &stored_file)?;
        current = Some(copy);
    }
    SideAnswer::Unchanged(_) => {}
    SideAnswer::Missing => log::info!("no server list is published"),
    SideAnswer::Unreachable(error) => log::info!("server list: {error}"),
    SideAnswer::Refused(why) => log::warn!("server list: {why}"),
}
// Go on with current: its content is the list.
```

| Answer | Meaning |
|---|---|
| `New` | The signature is good and the counter is higher than that of the copy you passed, or you passed none. |
| `Unchanged` | It is the copy you passed. |
| `Missing` | The host has no such file: HTTP 404 or 410. |
| `Unreachable` | No connection, a body that was cut off, a redirect, or another HTTP status. Some storage hosts answer 403 for a file they do not have. |
| `Refused` | A bad signature, an older counter, the same counter with other content, a file that is too large, or not a side file. |

**Store `copy.signed`, the whole file as it was published**, in a place that an update or a new install does not clear. It holds the content and the counter together, so a stop at a bad moment cannot part them. A game with no stored copy and no shipped one accepts any file you ever signed for this name. The same holds for files newer than the shipped one when the stored copy is damaged: the example then starts from the shipped copy, so that one bad file does not turn the list off for good.

When two copies of the game can run at once, hold a lock while you read the stored file again, pass it to `check` with the new `copy.signed`, and rename. Otherwise the slower copy could put an older file over a newer one.

A host can still hold a newer file back and go on offering the one the game has; the signature cannot show that.

With your own transport, call `SideFile::fetch` with a function that writes the body. It gets the path in the release directory, returns `io::ErrorKind::NotFound` when the host has no such file, and stops when a write fails, which happens after 1 MiB:

```rust,ignore
let answer = servers.fetch(RELEASE_KEYS, current.as_ref(), &mut |path, out| my_get(path, out));
```

`amper_update::Release` does not serve side files. On a game server, answer that request yourself with the file at `release_dir.join(servers.path())`.

To test it, publish a file, change one letter in it on the host and check that the game gets `Refused` and keeps its copy.

`AMPER_NO_UPDATE` does not turn side files off.

## Turn updates off for a test

Set `AMPER_NO_UPDATE=1` to keep the build that is running. `plan` then returns an empty plan, so the game reports its build as current, and `download` and `apply` fail without changing the install. An empty value or `0` leaves updates on. The [Windows boot check](windows-boot-check.md) sets the variable, so a staged build cannot update itself to the release the server still offers. A game that never calls `plan` needs its own check: read `amper_update::updates_off()`.
