# Step a 3D physics world

1. Run `cargo run -p amper_physics --example stack`. Six boxes fall onto a floor.
   A door swings about its left edge. The example fires a ray and prints the picked box.
2. Add `amper_physics` as a path dependency. Create a `World::new()` for gravity
   of 9.81 m/s² down the Y axis. Use `World::default()` for zero gravity.
3. Build a body and attach a shape. Boxes take half extents in metres.

```rust
use amper_physics::{World, rapier::prelude::*};

let mut world = World::new();
let id = world.bodies.insert(RigidBodyBuilder::dynamic());
world.attach(id, ColliderBuilder::cuboid(0.5, 0.5, 0.5));
let mut events = Vec::new();
world.step(&mut events);
```

4. Call `world.step` once inside each 60 Hz `amper_core::Rules::step`.
   Apply commands in seat order first. Set a kinematic body's next position
   with `set_next_kinematic_position`. Read poses after the step.
   The client can draw several frames per tick. Keep frame deltas out of physics.
   For a passive scene, `World` implements `Rules` with an initial snapshot and unit inputs.
5. Inspect the appended events. Use `sensor()` for triggers and `started()`
   for entry. The two collider handles identify the pair. Clear the buffer
   after consuming it. Both layer bitsets must intersect the other object's mask.
6. Call `sync_queries()` after manual edits if you need to query before stepping.
   Use a normalized direction with `raycast` to measure metres. Pass a full
   displacement to `shape_cast`. Its hit time is a fraction of that displacement.
   Use `overlap` for all intersecting handles. Pass `QueryFilter` to skip
   sensors, choose groups or exclude the casting body.
   Starting inside a solid can give a hit at time zero. Use `queries()` for
   custom sweep options and hollow rays. Ties follow the saved query tree.
   Use `contacts()` for contact points and impulses after stepping.
   Call `remove_collider` or `remove_body` to despawn and refresh the query tree.
7. Save `let checkpoint = world.snapshot();` with the game state.
   Restore with `world = World::restore(&checkpoint);` and replay the same inputs.
   Discard events from the abandoned ticks. Compare `checkpoint.hash()` at equal ticks.
   Use the same locked dependencies, native platform, body insertion order and
   input bits. Keep Rapier's enhanced determinism enabled. Snapshots are local
   rollback data for this revision. Recreate checkpoints and reference hashes
   after a physics codec change. Save long-lived scenes as text.

## Author a scene

1. Start with an `amper_edit::Document`. Give each physics entity a world
   transform with positive visual scale. Import `amper_physics::scene::PhysicsComponent`
   to write version 1 fields into the entity's component map.

```rust
use amper_physics::scene::{Collider, PhysicsComponent, RigidBody, Shape};

entity.components.insert("RigidBody".into(), RigidBody::Dynamic.fields());
let shape = Collider::new(Shape::Box([0.5; 3]));
entity.components.insert("Collider".into(), shape.fields());
```

2. Choose Static, Kinematic or Dynamic. Edit the collider's shape as JSON.
   Try `{"Sphere":0.5}` or `{"Cylinder":{"half_height":1,"radius":0.5}}`.
   Add extra shapes under names such as `Collider:pickup` for a trigger on a solid body.
   Offset is in local metres. Rotation is an axis scaled by its angle in radians.
   Set density, friction and restitution on each collider.
   Capsules use the same fields, with half height measured between cap centres.
   Use a convex hull for moving props. Use indexed triangle meshes for static scenery.
   For terrain, use `Shape::terrain(&terrain)` on a static body at the terrain
   origin. It copies samples, spacing and removed cells. Rebuild after sculpting.
3. Add `Joint::fields()` under `Joint` on the first body. Set `target` to
   the other body's document path. Give both anchors in their body's local
   coordinates. Choose Fixed, Hinge, Slider, Ball or Spring. Hinge and slider
   axes are local to each body. The stack example shows the door anchors.
4. Call `scene::load(&document)` to get a world and a path-to-body map.
   Keep that map with the world. Unknown component versions return an error.

## Measure a step

Run `cargo run --release -p amper_physics --example benchmark`.
It warms up for 60 ticks and reports mean milliseconds per step over the next
180 ticks with 1,000 awake boxes. Compare on the same hardware and build profile.
