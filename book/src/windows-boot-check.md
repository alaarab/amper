# Check that a Windows build boots in every graphics mode

Before publishing a Windows build, boot it on a Windows machine with a real GPU
in every graphics mode the game offers: Auto, Direct3D 12 and Vulkan. A driver
can hang in one backend while the others work, so test each mode separately.

## Keep the player's profile out of it

Amper reads `AMPER_PROFILE_DIR` before it picks a folder for player files. When
the variable is set, settings go to `config` under it and the pipeline cache to
`local` under it. Otherwise they use the platform folders. On Windows those come
from the shell, so `APPDATA` and `LOCALAPPDATA` cannot redirect them.

A game must put its own player files in the same place. Call
`amper_client::settings::config_dir()` and `data_local_dir()` instead of the
`dirs` crate for preferences, logs, replays and keys.

## Keep the build under test

A game that updates itself would replace a staged build with the release its
server still offers, and the check would lose the process. Every launch sets
`AMPER_NO_UPDATE=1`, which turns `amper_update` off; see
[Ship signed updates](self-update.md). `--updates` leaves updates on.

`--env NAME=VALUE` sets another variable for the game, and can be repeated, for
example a game's own switch for updates. `summary.txt` lists the variable
names, not their values.

## Run the check

Run `tools/windows-boot-matrix/run` in WSL on the Windows machine, or from
another host with `--host`, which runs it there over ssh:

```sh
tools/windows-boot-matrix/run --host test-pc --zip https://example.com/game-windows.zip \
    --exe-name Game.exe --key game --label "Game 1.2" --out boot-results
```

`--key` is the game's settings key. `--modes` defaults to `auto,d3d12,vulkan`.
Each mode runs twice: cold with a new profile, then warm with the profile the
cold run left. Auto starts with no saved settings. The other modes save their
backend in `settings.json`, as the settings menu does.

If the game moves old settings to another backend, pass `--settings FILE` with a
`settings.json` that the build saved. The tool changes only its backend, so the
game sees current settings and keeps the mode. Without it, a Vulkan row could run
on Direct3D 12.

The engine prints the backend it uses, and the results show it for every run. A
run on another backend than its mode asks for is unverified and fails, and so is
a run that reports none. Auto passes on any
backend.

The tool takes these steps:

* It refuses to start while the game is running. `--busy` takes a regular
  expression for more process names, and so does each line of the file that
  `AMPER_GAME_NAMES` names.
* It refuses a build that does not reference `AMPER_PROFILE_DIR`.
* It stops if a run changes the player's own folders.
* It records the seconds to the first window and to the menu, the engine's
  first scene frame (`amper:first-present`). It then watches the window for 15
  more seconds, so a game that freezes on its loading screen is caught.
* With `--watch SECONDS` it watches for up to that many seconds after the
  menu, until the engine has built every pipeline (`amper:pipelines-ready`).
  A slow machine then records its first scene as well. A freeze in that time
  fails the run too.
* It sets `AMPER_FRAME_HEARTBEAT`, which makes the engine print its presented
  frame count every second (`amper:frames`). A count that stops for 5 seconds
  is a frozen picture, even while Windows still reports the window as
  responding. `summary.txt` says when a build is too old to print the count.
* It saves a screenshot and the standard error.
* It closes the window, and force-stops the process after 10 seconds.

A mode passes when the menu appears within 60 seconds cold and 20 seconds warm.
A window that stops answering for 5 seconds is a hang, and so is no frame
after 60 seconds. A picture that stops changing for 5 seconds is a freeze. Hang results record how much CPU the process was using.
Change the limits with `--cold-limit` and `--warm-limit`.

Results go to `table.md`, `runs.jsonl` and `summary.txt` in `--out`, with
the GPU and driver version. The exit status is 0 when every mode passes, 1 on
a failure, 2 on a setup error and 3 while a game is running.
