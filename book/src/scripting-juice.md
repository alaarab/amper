# Write a game's rules in Juice

`amper_juice` runs rules in Juice, a compiled language with the syntax of TypeScript. One program has the rules
of the whole game, and one call of its `update` is a step for all objects. The [Rhai scripts](scripting.md)
stay as they are. Both can run in one game, on objects of their own.

1. Put the rules in a folder, such as `rules/game.juice`:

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
   let mut rules = amper_juice::Rules::open("rules")?;
   rules.tick(&mut scene, &mut host)?;
   ```

   `open` writes `amper.juice` into the folder. It has the types and functions that the rules get, with a
   line about each.

3. A list in the World whose items have a `thing: int` is a table. `enemies: Enemy[]` has a row for each
   entity with a component `Enemy`, in the order of their ids. Fields that the component has too are the same in
   both, so the inspector can change them. The others belong to the rules. `Rules::component("Enemy",
   &["speed"])` makes such a component.
4. An object has a number for as long as it exists. `world.scene.places` has the pose of each by number.
   `world.scene = Amper.add(world.scene, position)` makes one, and its number is `world.scene.last`.
   `Amper.remove` takes one out after the update.
5. What the engine should do goes into `world.out`: `Amper.play`, `blend`, `audio`, `spatial`, `stop`, `level`,
   `signal` and `impulse`. The host gets them as the same `Effect`s that Rhai scripts send. A signal is in
   `world.scene.signals` during the next update.
6. `Rules::physics` binds a physics world. `Amper.raycast` and `Amper.slide` use it, in an `update` that
   says `uses Engine` after its return type.
7. Tests are part of the rules, and need no engine:

   ```js
   test("an enemy walks", () => { ... })
   ```

## Rules that nothing may break

`never` says what must not happen after any step:

```js
never("an actor leaves the arena", (a: Actor) => Math.abs(a.x) > LIMIT)
never("a score goes down", (before: State, now: State) => now.score < before.score)
```

`juice test FOLDER`, from [Juice's repository](https://github.com/alaarab/juice), lets a bot play up to 1,000 games.
The bot is a function `bot(state: State, seed: int): Input` beside `start` and `step` or `update`. When a rule
breaks, the game is cut down to the input that matters and saved in `replays`, and every later `juice test`
plays it again. `examples/practice-juice/rules` has three such rules.

## Ship a game with its rules

Browsers and phones don't let a game compile rules while it runs. Its build script makes them a part of the game
instead:

1. Add the build script's half to `Cargo.toml`:

   ```toml
   [build-dependencies]
   amper_juice_build = { path = "../amper/crates/amper_juice_build" }
   ```

2. Build the rules in from `build.rs`. A mistake in them stops the build with the file and line:

   ```rust
   fn main() {
       amper_juice_build::rules("rules");
   }
   ```

3. Open them with `code!` and the same folder:

   ```rust
   let mut rules = amper_juice::Rules::open(amper_juice::code!("rules"))?;
   ```

A debug build on a computer still loads the folder, so `Rules::poll` takes in changes as before. A release build and
every build for a browser or a phone uses the rules inside the game, and `poll` finds nothing new. Both do the same,
down to the last bit. `code!("rules").built()` uses the ones inside in a debug build too.

The rules become C, so the build needs a C compiler for the game's target: Xcode for iOS, the NDK for Android, and
clang for a browser. Apple's clang can't build for browsers. On a Mac, install Homebrew's `llvm` and set
`CC_wasm32_unknown_unknown` to its `clang`. A Windows build with Microsoft's tools needs LLVM's `clang-cl`.

To leave the compiler out of a shipped desktop game too, depend on `amper_juice` with `default-features = false`.
Then add a feature of your own that turns on `amper_juice/live` while you write the game.

`scripts/web practice_juice` builds the practice game for the browser.

## Change rules while the game runs

Call `Rules::poll` before a tick. After a save it compiles the rules again and goes on with the same state. A new
field starts as what `start` or `newEnemy` gives it. After a mistake the old rules stay in use, and the error
has the file and line.

For [`amper agent`](agent.md), implement `Game::agent_reload`. The agent's `reload` tool calls it on a game that
is held, and gets the compiler's error if there is one. `examples/practice-juice`, the practice game with its movement in Juice, does this:

```sh
cargo build -p practice_juice --features agent
amper agent -- target/debug/practice_juice --agent
```

## Mistakes and going back

If an update fails, the scene, the physics and the rules' state are as they were before it, and the host gets no
effects. `Rules::save` remembers a moment, and `Rules::restore` goes back to it, for rollback. The same rules
and input give the same bits on every machine.

## Speed

`cargo run --release -p amper_juice --example against_rhai` plays the same enemies in both languages, checks
that every pose and effect is the same, and times them. `Rules::tick_alone` leaves the scene out, for a game
that keeps all of its objects in the World.

## Limits

The editor's script panel and debugger only know Rhai.
