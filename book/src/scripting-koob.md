# Write a game's rules in Koob

`amper_koob` runs rules in Koob, a compiled language with the syntax of TypeScript. One program has the rules
of the whole game, and one call of its `update` is a step for all objects. The [Rhai scripts](scripting.md)
stay as they are. Both can run in one game, on objects of their own.

1. Put the rules in a folder, such as `rules/game.koob`:

   ```js
   const FLOAT_BITS = 32
   interface Enemy { thing: int, speed: number }
   interface World { scene: Scene, out: Command[], enemies: Enemy[] }

   function newEnemy(): Enemy { return { thing: 0, speed: 2 } }
   function start(): World {
     return { scene: Amper.scene(), out: [], enemies: [] }
   }
   function update(world: World, actions: Actions, seconds: number): World {
     for (const e of world.enemies) {
       world.scene.places[e.thing].position.x += e.speed * seconds
       if (world.scene.tick % 60 == 0) world.out.push(Amper.play(e.thing, "step"))
     }
     return world
   }
   ```

2. Open them and tick them at 60 Hz:

   ```rust
   let mut rules = amper_koob::Rules::open("rules")?;
   rules.tick(&mut scene, &mut host)?;
   ```

   `open` writes `amper.koob` into the folder. It has the types and functions that the rules get, with a
   line about each.

3. A list in the World whose items have a `thing: int` is a table. `enemies: Enemy[]` has a row for each
   entity with a component `Enemy`, in the order of their ids. Fields that the component has too are the same in
   both, so the inspector can change them. The others belong to the rules. `Rules::component("Enemy",
   &["speed"])` makes such a component.
4. An object has a number for as long as it exists. `world.scene.places` has the pose of each by number.
   `world.scene = Amper.add(world.scene, position)` makes one, and its number is `world.scene.last`.
   `Amper.remove` takes one out after the update. If a generated name is taken, Amper adds a
   numeric suffix. A replacement starts with fresh private fields even when it reuses a number.
5. What the engine should do goes into `world.out`: `Amper.play`, `blend`, `audio`, `spatial`, `stop`, `level`,
   `signal` and `impulse`. The host gets them as the same `Effect`s that Rhai scripts send. A signal is in
   `world.scene.signals` during the next update. Use `Amper.impulse` for an integer impulse.
   It uses the otherwise unused position of an impulse command to preserve large values even
   with `FLOAT_BITS = 32`.
6. `Rules::physics` binds a physics world. `Amper.raycast` and `Amper.slide` use it, in an `update` that
   says `uses Engine` after its return type.
7. Tests are part of the rules, and need no engine:

   ```js
   test("an enemy walks", () => { ... })
   ```

## Use the client host

With the `client` feature of `amper_script`, register sounds and animation clips in
`amper_script::client::Bindings`. Call `bindings.sample(cx)` to read actions, then
`rules.tick(scene, bindings.host())?` and `bindings.dispatch(handle_simulation)`.
Call `bindings.present(cx, unknown)` when drawing. Without a window or sound device,
`bindings.present_to(&mut audio, &mut anim, unknown)` works with `Audio::null`.

`play` requests a clip. `level` requests a scene change (called `scene` in Rhai).
`audio` plays a centered sound and `spatial` plays at a world position. Both use the
mixer's default gain. `stop` targets the latest voice for that object and sound.
A stop before playback reaches `unknown`, as does a missing registration. So can a stop
for a sound that has already ended.
An object keeps its name for effects on its last tick. A sound request for
a slot that is already empty reaches `unknown` without starting a voice.
For music or a click that belongs to no object, use -1 as its number:
`Amper.audio(-1, "music")`. Ticks that are played again after a restore send their
effects again, so give them a host that drops what was already heard.

## Rules that nothing may break

`never` says what must not happen after any step:

```js
never("an actor leaves the arena", (a: Actor) => Math.abs(a.x) > LIMIT)
never("a score goes down", (before: State, now: State) => now.score < before.score)
```

`koob test FOLDER`, from [Koob's repository](https://github.com/alaarab/koob), lets a bot play up to 1,000 games.
The bot is a function `bot(state: State, seed: int): Input` beside `start` and `step` or `update`. When a rule
breaks, the game is cut down to the input that matters and saved in `replays`, and every later `koob test`
plays it again. `examples/practice-koob/rules` has three such rules.

## Ship a game with its rules

Browsers and phones don't let a game compile rules while it runs. Its build script makes them a part of the game
instead:

1. Add the build script's half to `Cargo.toml`:

   ```toml
   [build-dependencies]
   amper_koob_build = { path = "../amper/crates/amper_koob_build" }
   ```

2. Build the rules in from `build.rs`. A mistake in them stops the build with the file and line:

   ```rust
   fn main() {
       amper_koob_build::rules("rules");
   }
   ```

3. Open them with `code!` and the same folder:

   ```rust
   let mut rules = amper_koob::Rules::open(amper_koob::code!("rules"))?;
   ```

A debug build on a computer still loads the folder, so `Rules::poll` takes in changes as before. A release build and
every build for a browser or a phone uses the rules inside the game, and `poll` finds nothing new. Both do the same,
down to the last bit. `code!("rules").built()` uses the ones inside in a debug build too.

The rules become C, so the build needs a C compiler for the game's target: Xcode for iOS, the NDK for Android, and
clang for a browser. Apple's clang can't build for browsers. On a Mac, install Homebrew's `llvm` and set
`CC_wasm32_unknown_unknown` to its `clang`. A Windows build with Microsoft's tools needs LLVM's `clang-cl`.

To leave the compiler out of a shipped desktop game too, depend on `amper_koob` with `default-features = false`.
Then add a feature of your own that turns on `amper_koob/live` while you write the game.

`scripts/web practice_koob` builds the practice game for the browser.

## Use Koob types on the network

With `amper_core`, `amper_derive` and `amper_koob` as dependencies, call
`amper_koob_build::network("rules", &["Move", "Checkpoint"])` in place of `code("rules")`
in the build script. Rules that use `amper.koob` need
`Network::new("rules", &["Move"]).rules().build()` in place of `rules("rules")`.
Include the result in the game.

```rust,ignore
pub mod movement {
    include!(concat!(env!("OUT_DIR"), "/rules.network.rs"));
}
use amper_koob::network::Network;
let input = movement::Move::from_koob(script.call("idle", [])?)?;
let value = input.to_koob(&script)?;
```

The named types and their fields get `Wire`, `Delta` and `Default`. Records with only fixed-size
fields are also `Copy`, as required for `Rules::Input`. Use `Script::quick` for records without
lists or payload cases. The game still decides what to capture and restore for prediction.

Fields and cases keep declaration order. An `int` is an `i64`, a `boolean` is a `bool` and a
`number` is `values::Number(f64)` or `f32` with `FLOAT_BITS = 32`. The codec preserves the bits.
A `values::Text` holds up to 256 UTF-8 bytes and a `values::List` up to 64 items. Maps and recursive types stop the build.

These stop it too, each with an error that says what to do:

- a name in the build script that the rules don't declare. Koob's own `Input` and `Finger` don't count,
- a type that several files declare under one name, or that has type parameters,
- a name that Rust uses itself, such as a type `u64` or a field `move`. Give it another one in the rules.

The error names the file, or the folder if the rules have more than one file, and the type and field.

To keep existing wire widths and field codecs, use `Network::new(...).bind(...).build()`
as in `examples/practice-koob/build.rs`. Send the original Rust records. The generated
`From` and `TryFrom` convert their integer fields and check the ranges on the way back.
For a path with a dot, such as `held.move_x`, `nested("Command", "held", "crate::Held")` gives the
type of the record in between. Each field of the Rust records needs one in the rules. If one is
missing, rustc says `missing field` in the generated file: add it to the rules, and to `bind` if
its name differs.

Send `&movement::COMPATIBILITY.to_le_bytes()` with `Join::with_body`. After `is_join`,
call `amper_koob::network::check_join(movement::COMPATIBILITY, &frame[2..])` and refuse
the connection on error **before** offering a seat. The value covers the compiled sources,
the versions of Amper and Koob and the generated layouts. Include the schemas of any other
wire records in the check with `amper_core::wire::schema_fold`. Use the built rules for remote
matches and rebuild both ends when the rules change. A change of only a comment, a test or a file's
name counts as well, but not whether lines end in LF or CRLF.

`amper_net` refuses a packet with bytes behind the last record. For a frame that you read yourself,
such as a message on the control channel, do the same:

```rust,ignore
let mut reader = BitReader::new(bytes);
let order = movement::Move::read(&mut reader, &WireCx::default())?;
reader.finish()?;
```

Any bits can arrive as a `number`, also NaN and infinity, and any value as an `int`. A server
has to check what clients send before the rules get it:

```rust,ignore
if !input.speed.0.is_finite() {
    return Err("the speed isn't a number".into());
}
```

## Change rules while the game runs

Call `Rules::poll` before a tick. After a save it compiles the rules again and goes on with the same state. A new
field starts as what `start` or `newEnemy` gives it. After a mistake the old rules stay in use, and the error
has the file and line. Amper checks the signatures of `start` and `update`, the `scene` and `out`
fields of `World`, the type of `scene.tick` and the layouts of places and commands before taking over.

For [`amper agent`](agent.md), implement `Game::agent_reload`. The agent's `reload` tool calls it on a game that
is held, and gets the compiler's error if there is one. `examples/practice-koob`, the practice game with its movement in Koob, does this:

```sh
cargo build -p practice_koob --features agent
amper agent -- target/debug/practice_koob --agent
```

## Mistakes and going back

If an update fails, the scene, the physics and the rules' state are as they were before it, and the host gets no
effects. This includes the first update. Objects made by `start` appear in the scene only after
that update succeeds. A retry still receives pending external signals.

`Rules::save` remembers the World, pending signals and which component fields the scene shares
with the rules. `Rules::restore` puts these back, including shared fields on objects that return after
removal. Restore a moment on the same instance before the next successful reload. A failed
reload leaves the moment usable. The same rules and input give the same bits on every machine.

Before the first tick, a moment also remembers that startup is still pending. The first successful tick
supplies the initial scene for that moment. Restoring it puts the scene back and stages the objects from
`start` again on the next tick. Later moments use the poses and shared fields from the last successful
tick. Call `tick` after inspector edits if the moment should include them.

`restore` leaves the scene with the moment's objects only. It takes out an object that was put into the
scene after the last tick. An object that the game itself removed comes back with its place and the shared
fields, without its other components, whether it was hidden, and its parent's settings.

## Speed

`cargo run --release -p amper_koob --example against_rhai` plays the same enemies in both languages, checks
that every pose and effect is the same, and times them. `Rules::tick_alone` leaves the scene out, for a game
that keeps all of its objects in the World.

To compare the rules with a Rust model, run `cargo test -p amper_koob --test stress` for live rules
and `cargo test -p amper_koob_built built` for built-in rules. Both replay 8,192 steps from the same
seed. Set `AMPER_KOOB_STEPS` to replay more steps. Only live rules take in edits to the source.

For a longer timing and memory check, run each test on its own.

```sh
cargo test --release -p amper_koob --test stress long_live -- --ignored --nocapture
cargo test --release -p amper_koob_built long_built -- --ignored --nocapture
```

Each run times 200,000 ticks with 256 objects. The Koob time includes synchronizing the scene.
The Rust time covers the update with the objects already in order. Both leave the comparisons
out of the timings. The test reports live Koob lists and texts, and resident memory on Linux.

## Limits

The editor's script panel and debugger only know Rhai.
