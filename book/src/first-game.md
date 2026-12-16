# Your first game

Start with a working game and change one control. Run these examples from
the repository root after [setup](getting-started.md). Their sources live in
`crates/amper_client/examples/`.

## 1. Give the window a title

In `hello_window.rs`, change the title in `config()` from `"Hello, Amper"`
to a name of your choice. Run the example again.

```sh
cargo run -p amper_client --example hello_window
```

Check the title bar. The greeting inside the window stays the same because
the [UI](ui.md) draws it separately. Close the window to return to the terminal.

## 2. Reverse a control

```sh
cargo run -p amper_client --features net --example practice
```

Move the player, then close the window. In `practice/main.rs`, find where
the movement axis becomes input for a simulation tick.

```rust,ignore
{{#include ../../crates/amper_client/examples/practice/main.rs:91:92}}
```

Negate `movement.x` in the first line and rerun the command. Left and right
should trade places while forward and back stay the same. Undo the sign
change when you finish.

## 3. Trace the result

Follow `move_x` into `practice/rules.rs`. The rules receive a number, so
they can step the world without reading a keyboard or opening a window.
[The frame](the-frame.md) explains when the client draws that world.

To change what the player sees, try [lighting a scene](your-first-scene.md).
To see how inputs reach a remote server, run [the networked example](deterministic-rules-and-netcode.md#the-networked-example-net_game).
