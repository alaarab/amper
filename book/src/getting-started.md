# Set up Amper

This chapter takes you from a clean machine to a running window, then to a small game crate of your own.

## 1. Install Rust and Git

Amper needs Rust 1.100 or newer and uses edition 2024. The repository's `rust-toolchain.toml` pins the exact
version:

```toml
[toolchain]
channel = "1.100.0"
components = ["rustfmt", "clippy"]
targets = ["wasm32-unknown-unknown", "wasm32-wasip1", "x86_64-pc-windows-gnu"]
```

Install Git with your package manager. Install `rustup` from <https://rustup.rs>.
After cloning the repository, run `rustup show` in its root. `rustup` reads
`rust-toolchain.toml` and downloads 1.100.0, `rustfmt`, `clippy` and the listed targets on first use. If you build
a game outside the repository, install the same toolchain with rustup and select 1.100.0.

## 2. Install Linux packages

On Linux the client links against ALSA, udev and D-Bus through its dependencies, and it needs a Vulkan loader and
driver at run time. The CI image starts from Ubuntu 24.04 and installs a package set that includes:

```sh
sudo apt install git build-essential libwayland-dev libxkbcommon-dev pkg-config libasound2-dev libudev-dev libdbus-1-dev \
  mesa-vulkan-drivers libvulkan1 libegl1 libgl1-mesa-dri \
  libxkbcommon-x11-0 libx11-xcb1 libxrandr2 libxi6 libxcursor1 libxinerama1
```

The package list follows `ci/Dockerfile`. A machine with only a software Vulkan driver works for headless
rendering; the examples that open a window need a real display.

## 3. Get the source

Use `engine`, the default branch.

```sh
git clone --branch engine https://github.com/alaarab/amper.git
cd amper
```

## 4. Make a game you can play

The shortest way to a game of your own is a starter project. Build the `amper` command and create one next to
the checkout:

```sh
cargo build -p amper_tools --bin amper
target/debug/amper new Orbit --template third-person --folder ..
cd ../Orbit
cargo run
```

Move with WASD, hold the left mouse button to run and press Space to jump. The code is in `src/main.rs` and the
level in `scenes/main.json`. The first build compiles the whole engine and takes a few minutes. The other templates
are in [Start a project](project-manager.md).

## 5. Run the engine's examples

Examples are small programs inside the engine repository. Each shows one part of the engine. They are not projects
to copy: a starter or the crate in the next section is.

Start with these four programs in `crates/amper_client/examples/`.
For complete single-player games with controls and replay tests, see
[Play four local games](local-games.md).

`hello_window` opens a window, clears it to a dark blue and draws the words "Hello, Amper":

```sh
cargo run -p amper_client --example hello_window
```

Continue to [Your first game](first-game.md) to change the window title and player controls.

### More examples

`lit_scene` adds a 3D scene: a sun casts shadows from a box, a sphere and a capsule onto a large ground plane while
the camera orbits.

```sh
cargo run -p amper_client --example lit_scene
```

[Your first scene](your-first-scene.md) walks through it.

`skinned_character` loads a skinned glTF and blends idle and wave clips:

```sh
cargo run -p amper_client --example skinned_character
```

[Animated characters](animated-characters.md) walks through it.

`net_game` is a dedicated server and two windowed clients over a real transport:

```sh
cargo run -p amper_client --features net-server --example net_game -- server
cargo run -p amper_client --features net-server --example net_game -- client
cargo run -p amper_client --features net-server --example net_game -- client
```

Run the server in one terminal and the client command in two more. The server listens on `127.0.0.1:4433`; both
modes take another address as an argument. `-- --selftest` runs a headless server and two clients in one process
instead. [Deterministic rules and netcode](deterministic-rules-and-netcode.md#the-networked-example-net_game)
walks through it.

On a machine with no display, `lit_scene` and `skinned_character` can render one frame to a PNG instead. This still
needs a Vulkan adapter:

```sh
mkdir -p .scratch
cargo run -p amper_client --example lit_scene -- --screenshot .scratch/lit_scene.png
cargo run -p amper_client --example skinned_character -- --screenshot .scratch/skinned.png --at 0.5
```

To check that all four compile without opening anything, run:

```sh
cargo build --locked -p amper_client --features net-server \
  --example hello_window --example lit_scene --example skinned_character --example net_game
```

This is the command that was run when writing this chapter; it finishes without errors.

## 6. Write a game crate by hand

Starters link to an engine checkout. A crate that names a released engine instead needs no checkout. Create a normal
binary crate:

```text
my-game/
  Cargo.toml
  src/main.rs
```

For this tutorial, select the same development branch in `Cargo.toml`.
For a released game, replace `branch` with an exact `tag` as described in the [release policy](release-policy.md).

```toml
[package]
name = "my-game"
version = "0.1.0"
edition = "2024"

[dependencies]
amper_client = { git = "https://github.com/alaarab/amper.git", branch = "engine" }

[patch.crates-io]
wgpu-hal = { git = "https://github.com/alaarab/amper.git", branch = "engine" }
```

Amper carries a patched `wgpu-hal` that lets Direct3D 12 keep compiled shaders
between launches. Cargo applies patches only from the root `Cargo.toml` of the
game's workspace, so add the `[patch.crates-io]` line there and keep its
`branch` or `tag` the same as the engine dependency's.

For a checkout next to your game, use local paths for both entries.
After Cargo has cached the registry dependencies you can also build offline:

```toml
[dependencies]
amper_client = { path = "../amper/crates/amper_client" }

[patch.crates-io]
wgpu-hal = { path = "../amper/vendor/wgpu-hal" }
```

Put this in `src/main.rs`:

```rust,ignore
use amper_client::{
    Error,
    app::{self, AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
};

fn main() {
    app::run(
        AppConfig {
            title: "My Game",
            settings_key: "my-game",
            ..AppConfig::default()
        },
        MyGame::new,
    );
}

struct MyGame;

impl MyGame {
    fn new(cx: &mut InitCx<'_>) -> Result<Self, Error> {
        cx.render.set_clear_color([0.05, 0.06, 0.08, 1.0]);
        Ok(Self)
    }
}

impl Game for MyGame {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}

    fn present(&mut self, _: &mut PresentCx<'_>) {}

    fn ui(&mut self, _: &mut UiCx<'_>) {}
}
```

Choose a stable, nonempty `settings_key` using only ASCII letters, digits,
hyphens and underscores. A display title such as `"My Game"` contains a space
and cannot double as the key.

Run it with `cargo run`. The window clears to the colour set in `MyGame::new` and stays open until you close it.
`app::run` creates the window, the GPU device and every presentation subsystem, then calls the three hooks once per
frame. The hooks do nothing yet, which is why the window is empty.

`AppConfig::default()` uses `data` and `assets` as content roots, relative to the working directory. A program with
no content never reads them, so the directories do not have to exist. As soon as you load a screen, a model or a
sound, put the file under one of those roots.

## Next step

Try [Your first game](first-game.md) to see how a control reaches the simulation.

## Getting help

Search [GitHub issues](https://github.com/alaarab/amper/issues) for known problems.
[Report vulnerabilities privately](https://github.com/alaarab/amper/security/advisories/new).
