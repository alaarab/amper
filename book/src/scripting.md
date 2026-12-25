# Script an entity with Rhai

1. Run `amper editor examples/editor/project.json studio.json`. Select an entity.
   Click **Script** or press **F3**. The editor looks for `studio.amp` beside
   the scene. A new file starts with a short race.
2. Click **+ Attach**. Save the scene. Change **speed** in the inspector.
   Attach the same resource to another entity to give it independent state.
   Press **F6** to cycle through the scene script, `enemy.rhai` and other sibling `.rhai` files.
   Attach the enemy to a different entity. Each resource has its own exports.
3. Press **F11** ten times with the default speed. Each press runs a tick
   with the right action held. **F10** advances without input. **F2** toggles continuous trials. Hold the right arrow while running. The trial
   displays effects in the footer. **F5** discards the trial.
4. Try this script. Put one export on each line. The range comment sets
   the limits in the inspector. Unexported variables stay private. An export
   must stay writable. A later constant with the same name is an error.

   ```rhai
   export let speed = 2.0; // range 0 10
   let steps = 0;
   fn ready() { connect("finished", "stop_run"); }
   fn stop_run() { play("idle"); }
   fn physics_process(dt) {
       if steps < 60 {
           translate(Vec3(speed * dt, 0.0, 0.0));
           steps += 1;
           if steps == 60 { emit("finished"); }
       }
   }
   ```

5. Press **Ctrl+S**. The next tick keeps variables with matching names and
   types. Inspect `Runtime::warnings` for discarded fields. Use **Tab** to
   complete a name, **Ctrl+Space** to cycle matches and **F12** to jump to a definition in this script or an imported one. Press **F6** to go back, one jump at a time. If you have unsaved changes, **F12** shows an imported definition as a read-only preview and **Esc** returns. Hover over an API
   name to see the signature. Select with Shift and the arrow keys.
   Use Ctrl+C, Ctrl+X and Ctrl+V to copy, cut and paste.
   Ctrl+F selects the next match for the selection. Correct problems before running.
6. Click a line number. Press **F4** to step or **F10** to continue.
   Append `// break if steps > 10` to a line with a breakpoint to stop
   only after ten steps. Add `// watch steps * 2` on its own line.
   Select an expression and press Ctrl+W to toggle a watch. Ctrl+B uses the selection as a break condition on its line. Read the results, locals and call stack below the code. A pause expires after ten minutes.
7. Save `fn twice(x) { x * 2 }` in `math.rhai` beside the scene.
   Write `import "math" as m;` on its own line. Call `m::twice(steps)`.
   A game supplies module text by name to `Program::modules`, then calls
   `Runtime::install`. The script cannot read files.
8. Try `crates/amper_script/examples/enemy.rhai`. Give another entity
   a **Player** component. The enemy patrols until a player comes within
   six units horizontally. It attacks within one unit. A timer clears
   its cooldown after 30 ticks. The helper call `attack!()` shares its
   caller’s scope. Ordinary Rhai calls have their own local scope.
9. In a game, set `Runtime::seed` and register actions, sounds and clips
   in `client::Bindings`. Call `simulate` at 60 Hz and `present` when
   drawing. Handle scene requests in the simulation callback. Bind a
   physics world and position-controlled character colliders with
   `Runtime::physics` after loading the script. Sync queries before ticking.
   The host advances the world. Use `on_input(event)` for active action
   names, `physics_process(dt)` for movement and `process(dt)` for updates.
   Both callbacks run once per simulation tick. Signals arrive next tick.
   Duplicate signals with the same name are delivered once.
   To share signals, call `amper_script::tick_group(&mut [&mut race, &mut enemy], scene, host)?`
   once per tick. If a resource fails, the group discards pending effects and
   restores the scene, script state and physics snapshot.

10. Create a separate runtime for each resource in the game. Compile the
    enemy script and call `.named("enemy")` on its program before installing
    it. The default resource runs on entities without a **ScriptResource** key.
    Call `poll` on a native host to reload the main file and its modules.
    Budget 64 KiB for the source and up to 16 modules together. Each call
    gets 32,768 operations and the tick gets 131,072 across all entities.

## State and reload

Each attached entity has its own variables. A closure that reads a counter
sees that entity’s counter, including updates made earlier in the same tick.
A failed tick discards changes to captured variables too.

Reload keeps mutable data with matching names and types. A function variable
takes its definition from the new program. To change a signal handler on
reload, put a direct call such as `connect("hit", "flash")` in `ready()`
with both names written as strings. Changing or removing that declaration
updates existing entities. Calls inside conditions or helpers remain runtime
connections. Reload leaves timers running and skips the rest of `ready()`,
so spawning an object there still happens just once.

You can save incomplete source. Fix errors before attaching or stepping.
