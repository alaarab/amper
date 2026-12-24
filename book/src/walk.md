# Walk and preview a physics scene

## Walk up steps

1. Run `cargo run -p amper_physics --example walk`. Look for the centre of
   the capsule to rise twice as it crosses the two steps.
2. Give the player a position-based kinematic body and one solid collider.
   Keep its collider handle. Call `world.sync_queries()` after spawning.
3. Create a `character::Character::default()` from `amper_physics`.
   Set `max_angle` in radians. The default is 45 degrees.
   Set `step_height`, `min_tread` and `snap` in metres.
4. Each tick, pass velocity in metres per second to
   `let motion = player.move_and_slide(&mut world, handle, velocity);`.
   Include gravity. Keep a small downward velocity while standing.
   Use positive Y to jump. This releases the floor snap.
5. Check `motion.floor` before jumping. Clear upward speed on
   `motion.ceiling`. Use `motion.wall` to detect a blocked move.
   Read the actual displacement from `motion.translation`.
6. For a flat moving platform, set its next kinematic pose or velocity before the move.
   Set `push_mass` in kilograms for dynamic props. Zero disables the
   controller's extra impulse. Call `world.step` once per 60 Hz tick.

7. Keep vertical speed and the previous floor flag in your game state.
   Save both with the world for rollback. With `move_and_slide` a jump
   leaves the platform without inheriting its velocity. To take it along, keep a
   `character::Ride::default()` per player and call
   `player.move_and_ride(&mut world, handle, &mut velocity, &mut ride)`. On the tick the
   player jumps or walks off a kinematic platform it adds the platform's speed to
   `velocity`; carry that on while the player is in the air. Set `ride.on_leave` to
   `AddUpwardVelocity` to drop a downward part or `DoNothing` to switch it off. For upright capsules the controller
   checks a flat footprint under the rounded foot for stair support.

```rust
// Start with vertical_speed = 0.0 and grounded = false.
if grounded && jump_pressed {
    vertical_speed = 5.0;
} else {
    vertical_speed -= 9.81 / 60.0;
}
let velocity = vector![input_x * 3.0, vertical_speed, input_z * 3.0];
let motion = player.move_and_slide(&mut world, handle, velocity);
grounded = motion.floor;
if grounded || (motion.ceiling && vertical_speed > 0.0) {
    vertical_speed = 0.0;
}
world.step(&mut events);
```

## Preview a falling mesh

1. Open the editor. Select a loaded mesh. Click **Convex** below the
   viewport to fit a hull. This adds a static body if needed.
   Choose **Dynamic** under **RigidBody** in the inspector.
2. Select a floor mesh. Click **Trimesh** for a static triangle surface.
   Both buttons replace the primary collider. Undo restores it.
   Mesh scale is baked into the points. Regenerate after changing scale.
3. For a primitive, use Add Component to add **RigidBody** and **Collider**.
   Set the floor body to **Static**. Shape dimensions and joint anchors
   use metres independently of mesh scale.
4. Select a collider. Drag a gold dot on the green outline to resize
   it. Undo once to revert the whole drag. Pick a primitive under Shape.
   Dimensions gives box half extents. For round shapes, X is radius.
   For a capsule or cylinder, Y is half height.
   Rotation is a local axis multiplied by its angle in radians.
   The capsule height handle changes the distance between cap centres.
5. Add **Joint** on one body and pick a second body for Target.
   Set Local and Remote to the same point in their respective local frames.
   Yellow crosses mark anchors. The pink line marks the axis.
   Pick Hinge or Slider under Constraint and enter a nonzero Axis.
   For Spring, set rest length, stiffness and damping in X, Y and Z.
6. Click **Physics** to show all visible colliders and joints.
   Click **Simulate** to run the scene at 60 ticks per second.
   Click **Reset** to discard the preview. Save writes the authored poses.

## Compare two builds

1. Run `cargo test -p amper_physics -- --nocapture`.
   The fixture drops four boxes onto a floor. It runs twice, checks the
   snapshot hash at every tick and prints one hash for all 1,000 ticks.
   A second trace walks a capsule over two stairs for 90 ticks. It checks
   floor contact every tick and replays the walk from a snapshot.
2. Install the WASI target with `rustup target add wasm32-wasip1`.
   Run `cargo build -p amper_physics --example hash --target wasm32-wasip1`.
3. Run the example with a WASI runtime. For example, run
   `wasmtime target/wasm32-wasip1/debug/examples/hash.wasm`.
   Use your Cargo target directory if you set one.
   Add `--config .cargo/simd.toml` to step 2 to check the instruction set the
   WebGPU build uses.
4. Compare the printed hashes. The Linux x86-64 debug test and
   the WASI debug example under Node 24.14.0 both printed
   `f22a5ac87634e01a` for the stack and `1f4937de179b1be7` for the stairs.
   This checks these fixtures and locked dependencies.
   It does not cover browser hosts, arbitrary games, or snapshot compatibility
   between releases.
