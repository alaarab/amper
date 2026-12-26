# Animated characters

To load a file, see [Blend two glTF animations](blend-gltf.md). This chapter uses the
`--procedural` option to build a five-bone figure from shapes. It plays a looping wave
on a lit ground plane. The source is
`crates/amper_client/examples/skinned_character/main.rs`.

```sh
cargo run -p amper_client --example skinned_character -- --procedural
```

On a machine with no display, `--screenshot <file.png>` renders one frame; `--at <seconds>` picks the moment of the
clip:

```sh
mkdir -p .scratch
cargo run -p amper_client --example skinned_character -- --procedural --screenshot .scratch/skinned.png --at 0.5
```

## The model is data

A skinned model is an `amper_assets::Model` with three parts: a mesh whose vertices name the joints that move
them, a skin with bones and inverse bind matrices, and one or more clips of per-bone tracks. glTF is one way to
produce that model. The procedural path constructs the model directly so you can inspect each part.

The figure has five bones: hips, spine, head and two arms. Each capsule or sphere is skinned rigidly to one bone,
so the parts move as segments.

## The mesh

The model holds one mesh with `skinned: true`:

```rust,ignore
Model {
    meshes: vec![Mesh {
        name: "character".into(),
        lod: 0,
        transform: Mat4::IDENTITY,
        skinned: true,
        primitives,
    }],
```

Each primitive comes from a stock procedural shape. The example pairs each shape with the joint that moves it and
its offset in model space:

```rust,ignore
let parts = [
    (primitives::capsule(0.28, 0.24, 24, 6), HIPS, Vec3::ZERO),
    (
        primitives::capsule(0.27, 0.16, 24, 6),
        SPINE,
        Vec3::Y * 0.86,
    ),
    // A head of radius 0.16, resting on the head bone's origin.
    (
        primitives::sphere_radius(0.16, 24, 12),
        HEAD,
        Vec3::Y * HEAD_Y,
    ),
    (
        primitives::capsule(ARM_RADIUS, ARM_HALF_HEIGHT, 16, 4),
        ARM_L,
        Vec3::new(SHOULDER_X, ARM_BASE_Y, 0.0),
    ),
    (
        primitives::capsule(ARM_RADIUS, ARM_HALF_HEIGHT, 16, 4),
        ARM_R,
        Vec3::new(-SHOULDER_X, ARM_BASE_Y, 0.0),
    ),
];
```

The shapes are built at the size the character needs, so there is no scale factor to apply later.
`primitives::sphere_radius(radius, sides, rings)` builds the head at radius 0.16 in one call, and `capsule` takes
its radius and half height the same way. `skinned_part` then moves the shape's vertices by the offset and gives
every vertex one joint at full weight:

```rust,ignore
for vertex in &mut primitive.vertices {
    vertex.position = (Vec3::from_array(vertex.position) + offset).to_array();
    vertex.joints = [joint, 0, 0, 0];
    vertex.weights = [255, 0, 0, 0];
}
```

The joint index addresses a slot in the skin's joint palette; the weight is the fraction of the vertex that joint
moves. One joint at full weight is a rigid segment. A real character shares weights across a joint, but rigid parts
keep this example readable and still run the whole skinning path.

When a mesh is authored vertex by vertex instead of taken from a primitive, `Vertex::new` packs a position, normal,
UV, joint indices and weights exactly as the glTF importer does, and `Vertex::with_tangent` adds a tangent for a
normal map. `skinned_part` translates and rebinds a stock shape's vertices and shifts its bounds; it changes none
of the packed normal, tangent or UV.

The arm capsule's top hemisphere is centred on its shoulder joint, so a rotation at the shoulder swings the arm
without opening a hole where it meets the body.

## The skin and the inverse bind

The skin names the bones in parent-before-child order. Only the local rest translation differs from identity, so the
bind pose is this arrangement:

```rust,ignore
// The skeleton, in parent-before-child order. Only the local rest translation differs
// from identity; the bind pose is this arrangement.
let rest = |y: f32| Vec3::new(0.0, y, 0.0);
let bone = |name: &str, parent: Option<u32>, translation: Vec3| Bone {
    name: name.into(),
    parent,
    rest: Trs {
        translation,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    },
};
let bones = vec![
    bone("hips", None, rest(HIPS_Y)),
    bone("spine", Some(HIPS), rest(SPINE_Y - HIPS_Y)),
    bone("head", Some(SPINE), rest(HEAD_Y - SPINE_Y)),
    bone(
        "arm_l",
        Some(SPINE),
        Vec3::new(SHOULDER_X, SHOULDER_Y - SPINE_Y, 0.0),
    ),
    bone(
        "arm_r",
        Some(SPINE),
        Vec3::new(-SHOULDER_X, SHOULDER_Y - SPINE_Y, 0.0),
    ),
];
```

Each joint pairs a bone index with an inverse bind matrix. The example derives them from the rest pose:

```rust,ignore
// Palette order matches the bones here. Derive each inverse bind from the bone's bind
// pose in model space, walked up the parent chain.
let joints = Skin::inverse_binds_from_bones(&bones);
```

`Skin::inverse_binds_from_bones` walks the parent chain to build each bone's model-space bind transform, inverts
it, and returns one joint per bone in bone order. Here the bones, the joints and the vertices' joint indices all use
the same numbers, so a vertex's `joints` value is its bone index. A child's bind transform includes its parents',
and a joint that rests with a rotation has that rotation in its inverse too. When you have one bone's model-space
bind transform rather than the whole rest pose, `Joint::from_bind_pose(bone, bind)` inverts that `Trs` the same
way.

The inverse bind takes a vertex from model space into the joint's rest space. When the rig plays, the palette for a
vertex is the bone's current transform times its inverse bind, and the mesh moves with the pose.

## The clip

The wave is one `Clip` with four `BoneTrack`s:

```rust,ignore
Clip {
    name: "wave".into(),
    fps: CLIP_FPS,
    duration: CLIP_SECONDS,
    sample_count: samples,
    tracks: vec![
        // About 103 degrees out from hanging down, swinging 26 degrees either side.
        track(ARM_L, |t| {
            Quat::from_rotation_z(1.8 + 0.45 * cycle(t).sin())
        }),
        // The other arm hangs and sways a little, so the body is not stiff.
        track(ARM_R, |t| {
            Quat::from_rotation_z(-0.12 + 0.08 * cycle(t).sin())
        }),
        track(SPINE, |t| Quat::from_rotation_z(0.06 * cycle(t).sin())),
        track(HEAD, |t| {
            Quat::from_rotation_z(-0.08 * cycle(t).sin())
                * Quat::from_rotation_x(0.06 * cycle(t).cos())
        }),
    ],
}
```

A `BoneTrack` names a bone and holds samples of its local translation and rotation. This clip samples 30 frames a
second for two seconds. Every value is a sine of the same cycle, so the last sample equals the first and the clip
loops without a seam. Rotations are local to the bone's parent, which is why a shoulder rotation swings the whole
arm.

The example uses `sin` and `cos` from the standard library. That is fine here: a clip is presentation, not rules,
and the sampled values travel with the model.

## Registering it

The model goes to two places, and one call does both:

```rust,ignore
cx.register_skinned_model(CHARACTER, model)?;
cx.render.set_material_module(CHARACTER, material(true));
```

`InitCx::register_skinned_model` registers the model with the animation runtime, which copies the skeleton and
clips, and with the renderer, which keeps the mesh, under the same `ModelId`. That id ties the joint palette the rig
publishes to the mesh that samples it. The call rejects a model with no skin before either side keeps a copy, so the
two registries cannot drift apart. The material uses the engine's `mesh_vertex` entry point, which applies the skin
palette before the fragment shader runs, and the example's small `lit` fragment. The character has a shadow pass;
the ground does not cast one.

### Sharing clips between humanoids

Run `amper retarget map` with `--write-profile` once for the source and each target. Check
the printed names, especially the hands and feet. Build an `amper_assets::RetargetSet` from
the source model and its profile bytes. Once each target loads, pass its id, the set and
its profile to `Anim::register_retargeted` before adding rigs. You can now use the same clip
names in each graph. See `docs/retarget.md` for the load sequence and cache lifetime.

To inspect the result without a window, follow “Checking two targets” in `docs/retarget.md`.
Compare each column vertically. The smaller rig should lift the same hand at the same time,
even though it has fewer spine bones and twice the clip sample rate.

## Showing emission from Blender

On a Principled BSDF, set **Emission Color** and **Strength**. Blender exports the colour to glTF
`emissiveFactor` and can store strength above one in `KHR_materials_emissive_strength`. Connect an image
to Emission Color to supply `emissiveTexture`. Use the first UV map. Black texels block the glow and
white texels let it through.

Pack the export and run `amper art gameview` to see the result. To use the same material in the game,
replace the character's `set_material_module` call above with this call.

```rust,ignore
cx.render.set_emissive_material(CHARACTER);
```

The renderer adds emission after lighting, so even a black surface can glow. For a halo, use High,
set `cx.render.post.bloom = Some(Default::default())` and raise the emission above the bloom threshold.
On Medium and Mobile the colour saturates without a halo.

## The animation graph

`single_clip_graph` builds the graph a single looping clip needs without a JSON file:

```rust,ignore
// No graph file is needed for a single looping clip.
let graph = cx.anim.single_clip_graph("wave");
// The rig owns one character's pose. `add_rig` binds it to the graph and the model.
let rig = cx.anim.add_rig(CHARACTER, graph, &RigConfig::default());
if let Some(error) = cx.anim.binding_error(CHARACTER, graph) {
    return Err(error.into());
}
```

The graph has one base layer and one state, named `loop`, that plays `wave` on the `world` timeline forever.
`add_rig` binds it to the model and returns the rig that owns one character's pose. For a single clip, the call
above is the whole graph.

If the model is ready and binding fails, `add_rig` returns `RigId(u32::MAX)` and `binding_error` gives the reason.
If the model is still loading, the rig gets an ID immediately. When the model arrives, `sync_assets` reports
any binding failure through `on_error` once per model and graph. The reason stays available through `binding_error`.

### A graph file

A character with more than one clip is described by a graph file, a JSON document that `load_graph` reads. The
game sets parameters each frame; the graph decides which clips play, how they blend and when one state gives way
to the next. This one is for the same five-bone figure with four clips: `idle`, `walk`, `run` and `wave`. It
stands, walks and runs by a speed the game sets, and waves its arm once when asked, while its legs keep doing
whatever they were doing:

```json
{
  "graph": "figure",
  "params": { "speed": "f32", "wave": "bool" },
  "masks": { "upper": { "root": "spine" } },
  "layers": [
    {
      "name": "base",
      "timeline": "world",
      "states": {
        "idle": { "clip": "idle", "loop": true },
        "move": {
          "loop": true,
          "blend1d": { "param": "speed", "points": [[0.0, "idle"], [1.5, "walk"], [4.0, "run"]] }
        }
      },
      "transitions": [
        { "from": "idle", "to": "move", "when": "speed > 0.1", "blend": 0.2 },
        { "from": "move", "to": "idle", "when": "speed <= 0.1", "blend": 0.25 }
      ]
    },
    {
      "name": "upper",
      "timeline": "world",
      "mask": "upper",
      "states": {
        "none": { "empty": true },
        "wave": { "clip": "wave", "exits": [{ "marker": "release", "to": "none" }] }
      },
      "transitions": [
        { "from": "none", "to": "wave", "when": "wave", "blend": 0.15 }
      ]
    }
  ]
}
```

Read it from the top:

- **Parameters.** `speed` is a number and `wave` a boolean. They are the graph's only inputs; every condition and
  blend reads them. A rig starts with every parameter at zero (false).
- **The mask.** `upper` weights every bone from `spine` down its children at 1 and every other bone at 0, so a layer
  under it moves the spine, head and arms and leaves the hips alone.
- **The base layer** has two states. A layer starts in its first state, `idle`, unless it names another as
  `initial`. `move` is a blend: at `speed` 0 it is all `idle`, at 1.5 all `walk`, at 4 all `run`, and in between it
  mixes the two neighbouring clips. At 0.75 it is half idle and half walk; at 3 it is 40% walk and 60% run. Every
  clip in a blend runs on one shared clock, so walk and run stay in step as the mix changes.
- **Transitions** are checked every update in file order, those from `"*"` (any state) first. The first whose
  `from` is the current state and whose `when` holds moves the layer to `to`, blending over `blend` seconds (0.1
  at least). Write `"immediate": true` instead of `blend` to cut without a blend. Here `idle` gives way to
  `move` as soon as the figure moves faster than 0.1, and back.
- **`loop`** matters. A clip loops only when the model's animation sidecar marks it so or the state says
  `"loop": true`. A state that does not loop plays its clip once, and what follows depends on what leads out of
  it. With an exit or a transition out, the clip holds its last frame until one fires. With nothing leading out,
  a state on the locomotion layer (`base` here) is a binding error, unless it sets `hold_last` or `idle`; on any
  other layer the layer fades out when the clip ends, unless the state sets `hold_last` or `idle`, which keep the
  last frame showing.
- **The upper layer** sits on the mask and has its own states. `none` is empty: it plays nothing, so while the
  layer is in it the layer fades out and the base layer shows through. When the game sets `wave`, the layer fades
  in over 0.15 seconds playing the `wave` clip on the masked bones only. The `exits` entry leaves `wave` for `none`
  the moment the clip passes its `release` marker (a name from the model's animation sidecar), not at the clip's
  end, and the layer fades out again.

To send a layer somewhere without setting parameters, call `rig.travel(layer, "move")`. It walks the shortest way
through the graph and ignores the conditions on it.

The game loads the file once, looks up the parameters by name and sets them every frame:

```rust,ignore
let graph = cx.anim.load_graph(&DataPath::new("data/figure.graph.json"), &GraphVars::default())?;
let rig = cx.anim.add_rig(CHARACTER, graph, &RigConfig::default());
if let Some(error) = cx.anim.binding_error(CHARACTER, graph) {
    return Err(error.into());
}
let speed = cx.anim.param(graph, "speed");
let wave = cx.anim.param(graph, "wave");

// Each frame, from the simulation:
let mut rig = cx.anim.rig(rig);
rig.set_param(speed, velocity.length());
rig.set_param(wave, if waved_this_frame { 1.0 } else { 0.0 });
```

`wave` is read on every update, so a game sets it for the frame the wave starts and clears it after. Left set, the
figure waves again each time the clip reaches its marker. Driving the arm in Rust with `play` on a layer still
works alongside the graph: a played clip overrides the layer's state until it ends.

`speed` is one of four parameter names the engine reads for its own work as well (`speed`, `accel`, `move_angle`
and `turn_angle`, used by speed warp, procedural lean and foot placement). A graph with none of them binds and runs
the same way; the engine then measures speed from how far the rig's root moves.

### Adding strafing

Give each direction its own named speed blend, then use those names as points of an angle blend.
Align foot strikes at the same fraction of each clip with `cycle_offset`. Try 22.5° between forward
and right at three quarters of walking speed. The forward walk gets 9/16, the right walk 3/16,
and the two idle contributions add to 4/16. See “Direction by speed” in `docs/specs/anim-graph.md`
for the complete graph and a phase test with different stride lengths.

### Trying a graph without the game

`amper anim-graph` loads a graph against a model file, prints its parameters, layers, states and transitions, and
binds it. A missing required clip or bone fails the check. A missing marker in an `exits` rule gives a warning.
Use `--lean`, `--springs` and `--foot-placement` to bind the presets the rig names. Without `--lean`, the rig
checks `lean_fallback.default` if present. Loading a table with `--foot-presets` checks the limits of every unit
and the default, even without a selected unit. Given a script of parameter changes, the checker
checks every line, then steps the rig headless and prints every state change:

```sh
cat > wave.script <<'EOF'
0.5  speed=0.75
1.0  wave=true
1.1  wave=false
2.0  speed=3
2.5  speed=0
EOF
amper anim-graph figure.graph.json --model figure.glb --script wave.script
```

A binding error names the graph, the layer and state, and the clip or bone it could not find, for example
`graph "figure": state upper.wave: no clip named "wave" in the model`.

The whole graph format, with every field, its default and the rules a file must follow, is in
`docs/specs/anim-graph.md` in the engine repository.

### Moving with the clip

For a walk with travel on bone zero, set `"root_motion": true` beside `"loop": true`.
After `anim.update`, read `anim.layer_view(rig, base).unwrap().root_motion()`.
Rotate its `translation` by the orientation of the clip’s model axes in the world, move the
character through collision, and add `yaw` to its heading in radians. Pass the resulting transform
back as the rig root. Skip the usual speed-based displacement for this walk. Leave the option off
for in-place clips.

### A humanoid with actions

Open `tests/motion/humanoid.graph.json`. Run the matching test with
`cargo test --locked -p amper_anim --test graph humanoid_actions_from_the_book`.
It builds a figure with legs and six named clips. Load the file as above and cache the four
parameters and the `base` layer. Step through the following inputs.

1. Start with zero inputs. The base plays `idle` and the empty reaction contributes nothing.
   Set `speed` to 3. The one-second walk travels 2 m and the run 4 m. Half of each gives
   0.6 m over 0.2 s after the transition. Apply that displacement with `set_root` as above.
   Speeds below 2 while moving clamp to the walk.
2. Set `attack` to 1 for one evaluated update, then clear it. In the model sidecar set
   `"strike": [3, 5]` under `clips.attack` at 10 fps. Check `anim.motion(rig).unwrap().strike`
   after updating. It is true at 0.4 s and false at 0.6 s. Track which targets were hit during
   this attack if each should register only once. At clip end the first matching exit returns
   to movement or idle.
3. Pulse `hit` the same way. The reaction adds the change from the first hit frame to the
   spine while the legs keep moving. The test checks a spine turn of −0.2 radians at 0.4 s.
4. Hold `dead` true. The wildcard transition interrupts the base, the reaction fades away,
   and the non-looping death clip holds its last pose. No transition leaves death.

## Posing by time

The window lets the clip run on the engine clock. The screenshot mode instead pins the rig at the moment passed to
`--at`:

```rust,ignore
// The screenshot mode pins the pose; the window lets the clip run on the engine clock.
if let Some(seconds) = self.pose_at {
    cx.anim.rig(self.rig).set_time(seconds);
}
```

`RigMut::set_time` samples every layer at that clip time on the next update instead of advancing the clock, then
lets playback continue from there. The screenshot setup sets `pose_at`, renders a few frames and saves the last;
the window leaves it `None`. A game normally lets clips advance on the frame clock and has no use for seeking, but
a tool that captures one frame does.

## Placing the rig

The rig owns the pose and the root. The model faces -Z, as glTF models do, so a half turn points it at the camera:

```rust,ignore
// The rig root is where the character stands in the world. The model faces -Z, so a
// half turn points it at the camera.
cx.anim.rig(rig).set_root(Affine3A::from_rotation_y(PI));
```

`present` submits the ground and then the skinned instance. The rig's root already places the figure, so the
instance transform is the identity:

```rust,ignore
// A skinned instance is submitted with the rig whose palette skins it. The rig's root
// already places it in the world, so the instance transform is the identity.
cx.scene
    .skinned(CHARACTER, Lod::Lod0, self.rig, &look([0.42, 0.58, 0.82]));
```

A skinned instance is submitted with the rig whose palette skins it, not with a model-space transform, and a
skinned mesh's own transform is not applied. `Scene::skinned_at` is the same call with an instance root: it places
the instance only for a model-space rig, which is a `RigConfig::model_space` rig or one handed out by a
`PosePool`. Such a rig has no place in the world and publishes its palette relative to its own root, so several
instances can share one pose. A world-space rig's palette is already in world space, so `skinned_at` ignores the
root you pass and `RigMut::set_root` is what places it.

When a model or graph reload rebuilds a world-space rig, its sockets follow the current root in the rest
pose until the next evaluation. This also applies while the rig is out of sight.

Each primitive has one front face for the whole draw. The renderer checks the first four distinct nonzero
joint blends in index order. It uses the first that still has volume after applying the instance root.
If two parts of a one-sided mesh can reflect independently, put them in separate primitives.

Publish enough joints for every weighted index in the primitive, including its detail levels.
The renderer skips primitives whose palette is too short and logs the first mismatch.

## What to try

Give the wave a second clip and a graph state that switches on a parameter, scale the rig root, or load a glTF
character in place of `character()` and register it the same way. [The frame](the-frame.md) explains where
`present` and `after_anim` sit relative to animation, which is where a game reads the final pose or attaches a
socket.

### Retarget pixel proof

Run the retarget integration test with --nocapture to see Anim::presentation_copy_bytes for 1, 32 and 63 rigs. Register each mapped model once and add rigs against the same model ID to share its clips.

### Terrain sampling

Set `"terrain": true` on a locomotion state to enable ground queries.
For a standing pose, also set `"idle": true`. Pass a `PoseHooks` implementation to
`Anim::update_with_hooks`. In `ground_height`, sample the terrain at the supplied
world X and Z and return `Some(world_y)` in metres. Return `None` over a hole.
The foot eases back to the height supplied by `set_ground` or the clip floor.
Moving clips need stance contacts to follow downhill surfaces.

### Look smoothing

Add a look chain to the graph and enable `RigConfig::look`.

```json
{"look":{"chain":["spine","head"],"shares":[1,3],"max_deg":40,"half_life":0.08}}
```

Call `anim.rig(id).look_at(Some(world_point), 1.0)` on a world-space rig.
Shared model-space poses need targets in their own coordinates. Pass `None`
to release. Here the remaining turn halves every 80 ms of rig time, including
during release. Omit `half_life` for immediate changes.

### Reading units from above

For a dark model, try `setup.set_character_shading(model, 0.6, 0.25)` before building the
renderer. The first strength brightens edges in the base colour. The second adds a narrower
white highlight at grazing angles. Both are zero by default.

Choose a spare model ID and call `setup.register_ground_shadow(shadow)` once.
Alongside each unit draw, call `scene.ground_shadow(shadow, ground_point, 0.5, 0.6)`
for a half-metre radius and 60% centre opacity. Supply the floor point directly under
the unit. The disc is horizontal, so use it on level ground.

## Character outlines

Before registering a closed opaque mesh material, use
`let material = material.with_screen_outline(3.0, [0.04, 0.03, 0.07]);`.
The width is in scene render pixels before upscaling. The colour is display RGB.
The extra pass expands the back faces along projected, welded normals after skinning.
It preserves clip depth and tests against opaque geometry per sample. The opaque pass
marks stencil bit 7 so the rim cannot paint inside outlined actors. Reserve that bit
across the scene. The method leaves modules with an existing outline, stencil-enabled
opaque passes, no opaque pass or a nonpositive width unchanged. Nonfinite widths or colours also skip the pass.

Use standard `mesh_vertex` geometry with outward winding. For cutouts, mirrored meshes
or custom vertex deformation, supply a matching custom outline pass. MSAA smooths the
silhouette. Very coarse meshes still show their polygon edges.

## Checking a marker across a loop

Give a one-second `wave` clip a `release` marker at frame 7 in a 10 fps sidecar.
Use this looping state in a graph with a float parameter named `speed`.

```json
{
  "loop": true,
  "blend1d": {
    "param": "speed",
    "points": [[0, {"clip": "wave", "cycle_offset": 0.7}]]
  }
}
```

On entry, read `anim.events()` after the update. You should see one `release`.
Advance by 0.125 seconds and the list should be empty. Advance by another
2.875 seconds in one update and you should see three releases, one per lap.
Calling `anim.rig(rig).set_time(0.7)` instead of advancing silently positions
the clock on the marker. The next release comes a full lap later.

For a reverse one-shot on an overlay, use `"reverse": true` and `"loop": false`.
A terminal gesture fades out at time zero. Set `"hold_last": true` to keep
the pose at zero instead.
