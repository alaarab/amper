# Build a 2D platformer

1. Add `amper_physics` and `amper_2d` to your game. Use metres for physics. Pick a canvas scale such as 64 pixels per metre. Positive Y points down.
2. Create a floor and a player. Pass a rigid canvas transform to `rigid_pose`. Put the size in the shape. Rectangles use half extents. Capsules use the radius and half the distance between the end centres.

```rust
use amper_2d::{Transform2D, Vec2};
use amper_physics::dim2::{Body2D, CharacterBody2D, Shape2D, World, rigid_pose, canvas_transform};

let mut world = World::new();
let floor = Transform2D::from_position(Vec2::new(320., 360.));
let (_, platform) = world.spawn(
    Body2D::StaticBody2D, rigid_pose(floor, 64.).unwrap(),
    Shape2D::Rectangle(Vec2::new(5., 0.1)).builder().unwrap(),
);
world.set_one_way(platform, true);
let start = Transform2D::from_position(Vec2::new(160., 96.));
let (body, collider) = world.spawn(
    Body2D::CharacterBody2D, rigid_pose(start, 64.).unwrap(),
    Shape2D::Capsule { radius: 0.25, half_segment: 0.3 }.builder().unwrap(),
);
let mut player = CharacterBody2D::new(collider);
world.sync_queries();
```

3. Run this code once per 60 Hz tick. The controller and `World::step` both use that rate, and the controller treats positive Y as down. It does not read `world.gravity`. For another rate or direction see [below](#other-tick-rates-and-directions). Set a negative Y velocity to jump. Hold `drop_through` until the player clears a one-way floor. Use `floor_normal` to check for ground. The default slope limit is 45 degrees. The player snaps down steps up to 0.1 m.

```rust
player.velocity.x = 2.;
player.velocity.y += world.gravity.y / 60.;
player.move_and_slide(&mut world, |_| {}).unwrap();
let mut events = Vec::new();
world.step(&mut events);
let transform = canvas_transform(&world.bodies[body], 64.);
```

4. Spawn an `Area2D` for a trigger. Check `event.sensor()` and `event.started()` for entry. Check `event.stopped()` for exit. Use `RigidBody2D` for a falling object. Attach a joint with `world.joints.insert(a, b, joint, true)`. Import builders from `amper_physics::dim2::rapier::prelude`.
5. Set `collision_groups` on the collider builder. Pass the matching `QueryFilter` to `raycast`, `shape_cast` or `overlap`. Call `sync_queries` after a batch of edits before querying.
6. Save `(world.snapshot(), player)` before a tick. Restore both the controller and `World::restore(&snapshot)` before replaying inputs. The world hash covers physics state. Include controller state in your game hash.
7. In a canvas editor, draw the lines and handles from `shape.gizmo(transform, 64.)`. Call `pick` with the pointer and hit radius in canvas pixels. Pass that index and the new pointer position to `shape.drag`. Keep the old shape for undo. Save the returned shape with Serde.

8. For Amper editor documents, import `scene::PhysicsComponent` and `dim2::gizmo::{CollisionShape2D, ShapeSelection}` from `amper_physics`. Store `CollisionShape2D::new(shape).fields()` under `CollisionShape2D::NAME`. Use `ShapeSelection::gizmo` to read the current selection. Send each pointer sample to `ShapeSelection::drag` and call `history.end_drag()` on release. Undo restores the original shape.

9. Run `cargo run -p amper_physics --example gizmos2d` to print the draw lists for all six shapes. Each line holds an index and a canvas draw list. Draw the filled polygon, then the line pairs, then the circular handles in screen pixels. Concave shapes are hollow edge sets. Dragging a shared vertex updates both connected edges.

## Other tick rates and directions

Call `player.move_and_slide_with(&mut world, &options, |_| {})` with `MoveOptions { tick_rate: 120., up: vector![-1., 0.] }`. `up` points away from the floor, here for gravity to the right. Step the world with `world.step_at(120., &mut events)`, set `world.gravity` to match and divide it by the same rate. A one-way surface still holds on its own local negative Y side, so turn the collider with the floor. Keep one rate for the life of a world: replays depend on it.

## Many characters

`CharacterBody2D::move_all(&mut world, &mut players, &MoveOptions::default(), |index, hit| {})` moves a slice of characters in order. The result equals calling `move_and_slide` on each, bit for bit, but the work no longer grows with the square of their number. Call `sync_queries` first if you added or removed bodies since the last step. Run `cargo run --release -p amper_physics --example characters2d` to compare both.

## Play Lantern Run

Run `cargo run -p amper_physics --example platformer`. Use the left and right arrows to climb the ramp. Press Space to jump through the gold ledge. Hold Down to drop through it. Jump onto the pink ferry, ride it to the right and jump across to the lantern. Collecting it lights up the sky. Press R to start over or Escape to quit.

Run `cargo test -p amper_physics --example platformer` to replay the route. Pass `-- lantern.png` to the run command to capture the start without opening a window.

## Moving floors

Set the platform's next kinematic position and rotation before calling `move_and_slide`. For velocity-driven Rapier bodies, set linear and angular velocity instead. The rider stays upright. Read `platform_velocity` after the move for the velocity of the floor at the contact point in metres per second. It clears in the air.

On departure, the controller adds the platform velocity at the rider's origin to the character's own velocity. Set `platform_on_leave` to `PlatformOnLeave::AddUpwardVelocity` to ignore downward motion while retaining horizontal motion, or `DoNothing` to skip inheritance. Preserve the resulting velocity between ticks for airborne momentum.

## Edit a physics scene

Run the desktop editor with the sample scene.

```sh
cargo run -p amper_tools --bin amper -- editor examples/editor/project.json physics2d.json
```

Select a node in the hierarchy. Choose **Add physics** on a bare node. Click **Body** and **Shape** to cycle through the four body types and six shapes. Drag the blue pivot to move, green handle to rotate and orange handles to resize or move vertices. Escape cancels a drag. Use Z and Y for undo and redo, then S to save.

**Simulate** runs the scene's physics bodies at 60 Hz. **Reset** returns to the authored poses. Preview transforms stay out of the scene file. Each node's optional `physics` object contains a `body` and a `collider`. The editor uses 64 pixels per metre and requires unit world scale with no skew. Shape dimensions are in metres.
