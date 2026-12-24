# Bake navigation and route agents

1. Add **NavigationRegion** to a scene node in the desktop editor. With one
   region, the whole scene supplies geometry. With several, each region
   owns its subtree up to the next region. Match cell size, height and
   radius across regions. Set **Layers** to zero to disable a region.
   Select a region to preview its endpoints and layer mask. Set the cell size in metres. Set height to the headroom
   your agent needs and radius to its distance from a wall.
2. Set **Start** and **Goal** in world coordinates. Wait for models to load.
   Press **Bake** on the viewport toolbar. Green lines trace convex patches.
   Press **Simulate route** (**Route** in a narrow window) to preview the route in gold. Bake again after edits.
   Save the scene to keep the settings. **Bake** also writes a sibling
   file such as `studio.nav.json`. Keep it with the scene. Load it with
   `let (map, micrometers) = NavigationRegion::decode(&bytes)?;`.
   Divide the returned scale by a million to get metres per cell.
   The route preview updates after edits. Bake to update the file.
   Add **NavigationExclude** to skip a mesh. Moving bodies, CharacterBody
   and NavigationAgent nodes are skipped. All Collider and Collider:name components take precedence
   over Mesh. Add a static RigidBody and a box Collider with no rotation.
   Set half-extents in metres. Mesh scale does not resize the box.
   Baking includes its offset and skips triggers.
   Add **NavigationArea** to a surface to set its layers, travel and entry
   costs. Add **NavigationLink** for a jump or ladder. Give it a unique
   ID and world endpoints within two cells of the floor. Clear **Both**
   for a one-way link. **NavigationAgent** marks a stationary agent for
   the moving preview to yield to. Stop the route and start it again to restart.
3. In a game, add the workspace crate `amper_nav`. Convert geometry to
   integer cells before sending it to peers. Y points up. Cell [x, y, z]
   stands at [x + 0.5, y, z + 0.5]. Use the same rounding on all peers.
   Submit static triangles and solid boxes. Wind floors counterclockwise
   as seen from above. Reverse winding blocks movement. A box excludes its maximum
   boundary. Give walls no walkable top.

```rust
use amper_nav::{Area, Geometry, NavigationRegion, Settings};

let mut map = NavigationRegion::new(Settings::default());
let floor = Geometry::Collider {
    min: [0, -1, 0], max: [16, 0, 16], top: Some(Area::default()),
};
let wall = Geometry::Collider {
    min: [6, 0, 0], max: [7, 4, 10], top: None,
};
map.rebake([0, 0], &[floor, wall]);
let route = map.path([1, 0, 1], [12, 0, 1], 1).unwrap();
assert!(route.points.len() > 2);
```

4. Each tile spans 16 by 16 columns. Divide X and Z with `div_euclid(16)`.
   After moving a wall, rebake tiles touching its old or new bounds expanded
   by the radius. Pass every surface in each expanded tile. Apply changes
   before queries at the same simulation tick. Supply terrain masks through
   `set_mask` for unbaked cells. A baked tile wins even when empty.
   To use the same rule with streamed terrain, assign
   `stream.navigation = Some((map, floor_y, layers))` in terrain cell units.
   Call `unload` to return a tile to mask queries.
5. Set each area's layer bits. A query needs a shared bit with each surface
   and link it uses. Travel costs at least one per cell. Enter adds a fee
   when area properties change. Path cost is measured before string pulling.
   Push a `Link` into `map.links` for a jump or ladder. Give it a unique id,
   two exact floor cells, a layer mask, a cost and a direction flag (`both`).
   At each index in `route.links`, play the action for that id and resume
   at the next point.
6. Steer each `Agent` toward its next waypoint. Use integer subcells per
   tick for preferred velocity and speed. Call `avoid(&mut agents, 10)`
   once per tick. Keep agents in stable network id order to resolve
   exactly coincident spawns. Apply the returned velocities together. Check the resulting
   positions against the floor and physics before moving. Avoidance samples
   planar velocities and cannot guarantee separation in a packed corridor.
   Use separate layers for agents on different storeys.

Keep geometry within 16 million cells of the origin, radius at most 16 cells,
height from 1 to 1024 and climb below height. Keep agent positions within
one billion subcells, radius and velocity components within 100000, and
the avoidance horizon from 1 to 1024 ticks.

## Follow a route in the game

1. Create `NavigationAgent::new(start, goal, radius, speed, layers)`.
   Start and goal are floor cells. Radius and speed use 32 subcells per
   cell. Choose a speed from 1 through 16 subcells per tick.
2. Call `navigate(&map, &mut agents, 30)` on the fixed simulation tick.
   It follows a cached route, applies avoidance and advances each
   agent. Read X and Z from `agent.body.position` and Y from `agent.floor`.
   Keep the array in network ID order. Avoidance ignores separate floors.
   After 120 ticks without progress toward a waypoint the agent reports
   `Blocked`. Failed searches stay cached until the map, links, position or query changes. Call `agent.replan()` once the obstruction clears.
3. Handle `Motion::Traverse { id, to }` by running the jump or ladder
   action. Call `agent.complete_link_checked(&map)` when the action finishes.
   It returns false if the landing or link disappeared.
   Check for `Motion::Arrived` or `Motion::Blocked` before changing goals.
4. Coincident floor areas combine their layers and use the largest travel
   and entry costs. Keep surfaces separate to give them different prices.

## Background baking

**Bake** snapshots the scene and shares the mesh arrays with a worker. The
toolbar shows **Cancel** and the percentage complete. You can move the
camera during baking. Cancel, select another region or edit the scene to
discard pending work. Only a result accepted by the viewport replaces
the previous export. **Simulate route** also uses the worker when it needs a bake.
Scene inspection and the final file rename run on the viewport thread.

For runtime edits, call `map.queue_rebake(tile, geometry)` with an
owned vector of geometry. Use `queue_regions` for tagged geometry. At the
start of each frame call `map.poll_rebakes(2)` to examine up to two
tiles. Native builds examine completed results. Browser builds bake each
tile on the calling thread. Start with a budget of one in a browser.
Repeated edits replace queued geometry for that tile.
The call returns the number published. Superseded results count
against the budget and cannot overwrite later edits or unloads. Queries
see the previous tile until publication. `pending_tiles()` counts current
requests. Each waiting tile keeps its geometry in memory and the queue has no
limit of its own. When you stream a large world, queue the nearest tiles
first and add more only while `pending_tiles()` is below a limit you choose,
such as 64. Call `unload` for a tile you no longer need. It frees the queued
geometry at once. Worker completion depends on scheduling. For lockstep games,
synchronize the publication tick across peers or bake synchronously.

## Routes and signals

`map.query(start, goal, layers, Postprocess::CorridorFunnel)` returns a
route with XYZ **subcell** positions (32 per cell). The funnel tightens
around the portals between convex patches. Use
`Postprocess::EdgeCentered` to visit each shared edge midpoint. Set
`agent.postprocess` to the same enum. `agent.route()` exposes the cached
route. `route.segments[i]` describes travel from point i to i + 1 as
`Segment::Region(id)` or `Segment::Link(id)`. Read
`agent.current_segment()` for the active segment. A change of target,
layers, mode, links, published tiles or external position invalidates
the plan.

Pass pairs of region ID and geometry to `rebake_regions` to distinguish
adjacent regions with equal costs. Untagged geometry uses zero. Editor
IDs start at one in sorted scene path order. Coincident tagged floors
report the smallest nonzero ID. These IDs survive export and reload.

Read `agent.signals` after each tick, before the next call overwrites it.
`VelocityComputed` contains the applied XZ velocity. `LinkReached` fires
once at the departure centre and `TargetReached` once on arrival.
The game still calls `complete_link()` after its traversal animation.

## Avoidance and canvas agents

Pass obstacles to `navigate_with` or use `avoid_with` for standalone
bodies. A `NavigationObstacle3D::Boundary` is a two-sided closed XZ
outline or a two-vertex wall. A `Disc` takes a centre, radius and velocity.
Update the centre each tick for moving obstacles. All lengths are in
subcells. Obstacles steer local motion. Bake persistent obstructions into
the map as well when paths should go around them.

Set `agent.avoidance.layers` to advertise membership and `mask` to select
what this agent avoids. Both initially copy the pathfinding layers and can
then change independently. Higher priority agents ignore lower priorities.
Equal priorities share the correction when both masks match. Smoothing
weights previous velocity against four parts preferred velocity. Zero
disables it. The solver limits this weight near rest and at waypoints
to prevent rounding stalls. Walls use at least four ticks of lookahead.
Use separate avoidance bits for overlapping storeys.

In `amper_2d`, pass integer pixel outlines to
`NavigationRegion2D::bake(&outlines, radius_pixels, layers)`. The even-odd
fill handles concavities and holes in either winding. Create
`NavigationAgent2D::new(start, goal, radius, speed, layers)` with pixel
cells for endpoints and 32 subpixels per pixel for radius and speed.
Call `region.advance(&mut agents, horizon)` each fixed tick. Copy
`agent.position()` into the canvas transform and use `set_target` to reroute.

## Square kilometre benchmark

Run `cargo run --release -p amper_nav --example world` on Linux. This
sample used an Intel Core i9-13900H, seed 196, two flat terrain triangles,
one metre cells, default settings and 5,000 distinct 2 × 2 m solid boxes.
The 3,969 tiles contain 980,000 walkable cells. The cold time includes
binning. Peak RSS is for the whole process, including input and query memory.

| Measurement | Result |
| --- | ---: |
| Cold bake | 1.189 s |
| Repeat with identical tile inputs | 0.642 ms |
| Peak RSS | 57,120 KiB |
| 256 distributed funnel queries, p50 / p99 | 0.982 / 2.571 ms |
| 1,000 agents with 5,000 obstacle discs, p50 / p99 per tick | 2.158 / 2.296 ms |

Queries averaged 711 cells of travel. Each thread reuses its search
frontier and visited table. Avoidance hashes nearby bodies and discs
into buckets. The timing covers 100 solver calls with a 30-tick horizon
and excludes position integration and pathfinding. These measurements
describe one run on sparse terrain. Dense crowds and stacked floors can
cost more.

## Doorway replay

Eight staggered approach lanes merge into four through a 58-subcell
door. Steering supplies one-way lane targets. The solver handles wall and
neighbour corrections with smoothing 2 and a two-tick agent horizon.
All 200 agents passed in 321 ticks with zero stops, backward steps or
lateral direction reversals within three ticks. The minimum centre
distance was 15 subcells for diameter 12. The test checks this guided
flow.

## Pass another queue

1. Give each agent a preferred velocity toward its destination, even when
   stopped. Opposing agents use these headings to choose a passing side.
2. Leave room for two agents abreast. The regression test sends two queues
   of eight through the same 58-subcell opening with a one-tick horizon.
3. For single-file passages, schedule one direction at a time. Avoidance
   cannot make space for a second queue in a narrow corridor.

![Doorway at tick 160](images/navigation/160.png)

The camera is fixed on the doorway. View frames at ticks
[0](images/navigation/000.png), [40](images/navigation/040.png),
[80](images/navigation/080.png), [120](images/navigation/120.png),
[160](images/navigation/160.png), [200](images/navigation/200.png),
[240](images/navigation/240.png), [280](images/navigation/280.png)
and [320](images/navigation/320.png). The `doorway` example in
`crates/amper_nav/examples` records the positions these frames show:

```sh
cargo run --release -p amper_nav --example doorway -- "$(mktemp -d)"
```
