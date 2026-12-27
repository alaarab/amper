# Review playtest crashes

1. Add `amper_crash` to the game. Choose a dedicated per-user directory. On Unix use mode 0700. On Windows restrict the directory ACL to the player.
   Pass the executable SHA-256 from your build's `amper_provenance::Provenance`.
   Install once before starting game threads.

   ```rust
   let inbox = amper_crash::Inbox::open(&private_dir, &build.sha256)?;
   inbox.install();
   let _monitor = amper_crash::native::attach(&inbox, &helper_path)?;
   ```

   Ship the matching `amper-monitor` binary and keep the guard alive.
   The helper uses minidumper and crash-handler (MIT or Apache-2.0).
   Use it on Linux, Windows and macOS. Android needs permission to run a
   separate helper. On Windows it catches crashes and aborts of C and C++
   code, but Windows ends a program at `std::process::abort` without asking
   it. Keep panic capture if startup fails. iOS has panic
   capture only. Browser games use `install_browser_hook` with a local
   storage callback and supply their own persistence and transport.
   A caught panic can also generate a report.

2. Keep debug information in release builds. Call
   `amper_crash::archive(&symbols, &build, &debug_file)` for each private file.
   For shipping, build with debug line tables and stripping disabled first.
   Keep that executable and strip a copy for distribution.
   Use the final shipped binary's hash even if you strip it. Keep dSYM
   bundles intact alongside the archived executable. Install Breakpad
   `dump_syms` and Rust `minidump-stackwalk` on your analysis machine.
   From examples/crash-collector, index each module and walk a received dump.

   ```sh
   python3 symbolicate.py symbols "symbols/$BUILD/$MODULE"
   python3 symbolicate.py symbols "reports/$REPORT.dmp"
   ```

   Index the game executable without flags. Pass `--library` for dependencies.
   You can also pass a .panic report to recover stripped executable frames
   from saved offsets. This writes a sibling .trace file. Keep symbols off the public server.
   For a local playtest set `AMPER_PLAYTEST_REPORTS` to the same directory
   as the game inbox. Close the script editor with F3 and disable any plugin that uses [F12](editor-shortcuts.md). Press F12 in the scene editor to read the latest report.
   Use Left and Right to change reports and Page Up or Page Down to read
   the stack. Press Escape to close it. With the directory configured the
   editor checks for new reports every two seconds. Set
   `AMPER_PLAYTEST_SYMBOLS` to the private symbols archive to walk dumps
   automatically. Only enable this on trusted local playtests.

3. Choose a long random password for the local viewer. In Bash run

   ```sh
   read -rs password
   export AMPER_VIEW_AUTH=$(printf 'reviewer:%s' "$password" | base64 | tr -d '\n')
   unset password
   ```

   Start the collector from the workspace with
   `cargo run -p amper_crash --example collector`. Visit
   `http://127.0.0.1:8787/` and sign in as `reviewer`. Only proxy POST /reports through HTTPS.
   Restrict access to the machine and the reports directory. Set a request
   deadline, rate limit, disk quota and deletion schedule. Delete expired
   files from reports or use authenticated HTTP DELETE /filename locally. Treat dumps as untrusted input.

4. To use the built-in prompt, register your game fonts with egui.
   The crash crate does not bundle fonts. Create a review with
   `consent::Review::new(&inbox, destination)?` on restart. Call
   `review.show(ctx, &inbox)?` each frame until it returns true.
   For a custom flow iterate `inbox.pending()?`. With no configured endpoint,
   offer local deletion only. Otherwise validate the exact URL with
   `Destination::new`. Show one egui `consent::dialog` at a time with that
   URL, report kind and file size. On a choice call
   `inbox.decide(&path, choice, Some(&destination))?`. Move to the next
   report even for Later. Reports over 32 MiB need local review.
   On a worker call `destination.flush(&inbox, analytics_enabled)?` at
   startup and after approval. Retry after reconnect. Changing the URL
   leaves previously approved files in their old queue. Offer an action to call
   `inbox.withdraw()?` on the same worker to delete all unsent uploads.

5. Start analytics off. Offer a separate checkbox naming the endpoint
   and events. Serialize preference changes and uploads on one worker.
   Call `destination.telemetry(&inbox, enabled, Some("tutorial_complete"))?`
   for each named event. On withdrawal call it with false and None to
   erase pending events. Never include player identifiers in event names.

## Privacy note template

[Studio] stores crash reports on this device. You can delete them or send
individual reports to [URL] for debugging. They include a build hash,
time, process number and error details. Paths and memory may reveal private
data. Approved reports retry when online. Optional analytics sends [event
names] to the same destination for [purpose]. Turn it off in [settings].
We retain reports and access logs for [period]. Contact [address] for deletion.
