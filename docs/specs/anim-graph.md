# Animation graph format

An animation graph is a JSON file that says which clips a character plays, how they blend and when one gives way
to another. A game loads it once with `Anim::load_graph`, binds it to a model with `Anim::add_rig`, and then only
sets parameters and, when it wants, plays clips on layers directly. This page describes every field, its default,
and the rules a file must follow. The tutorial with a worked example is the "Animated characters" chapter of the
book (`book/src/animated-characters.md`).

The code is `crates/amper_anim/src/graph.rs` (format, checks, binding), `condition.rs` (conditions), `layer.rs`
(what a layer does each update), `procedural.rs` (lean and spring presets) and `feet.rs` (foot placement presets).
The examples on this page are complete files for a five-bone figure (bones `hips`, `spine`, `head`, `arm_l`,
`arm_r`, with `spine` under `hips` and the rest under `spine`; clips `idle`, `walk`, `run`, `walk_left`,
`walk_right`, `wave`, with a `release` marker in `wave`). A test (`crates/amper_anim/tests/graph.rs`) loads and
binds every one, with each rig preset named, and binds the foot placement example to the figure with legs added.

## Loading, checking and binding

A graph goes through three steps, and each can fail with an error:

1. **Load** (`load_graph(path, vars)`). Each `{name}` in the file's text is replaced with the value `vars` gives
   for `name`, before parsing, so `"{unit}_idle"` can become `"knight_idle"`. The JSON is parsed and the graph is
   checked on its own (see [Load errors](#load-errors)). A missing required field or a value of the wrong type
   fails with the JSON parser's message, which gives the location in the file. Fields the format does not know are
   ignored, so a misspelt field name is not an error: it is silently left out.
2. **Bind** (`add_rig(model, graph, config)` or `validate_graph(model, graph)`). Clip, marker and bone names are
   resolved against one model (see [What binding checks](#what-binding-checks)), and `add_rig` also binds the
   [rig presets](#rig-presets) its `RigConfig` names. `add_rig` keeps the error, and `binding_error(model, graph)`
   returns it; `validate_graph` returns it. Either way the message starts with `graph "<name>": ` and then names
   the layer and state (`state upper.wave`), the mask, the look chain or the preset, and the clip, marker or bone
   that was not found or the rule that failed.
3. **Run** (`update`). The rig steps each layer, blends the layers into one pose, and applies foot placement,
   lean, springs and look-at.

`amper anim-graph` runs the first two steps from the command line and can then step the rig with a script (see
[Checking a graph](#checking-a-graph)).

`Anim::single_clip_graph(clip)` registers a graph without a file, named `single_clip:<clip>`: one `base` layer
with one state, `loop`, that loops `clip` on the world timeline.

### Binding shared humanoid clips

Use `Anim::register_retargeted` on a ready asset before graph binding to add a shared clip set.
Clip names stay as authored on the source. Masks, sockets, look chains and foot presets still
use **target** names. The sidecar’s clip contacts use mapped target names. The normal graph
checker sees only clips in its model file. For an offline check, use a merged pack or
`Anim::validate_graph` after registration. See [runtime retargeting](https://github.com/alaarab/amper/blob/engine/docs/retarget.md#loading-at-runtime).

The [playback proof](https://github.com/alaarab/amper/blob/engine/docs/retarget.md#checking-two-targets) binds the same `single_clip_graph`
to two mapped targets, then compares published joint directions at equal times. A separate
test compares every palette matrix for a local clip before and after adding shared clips.

## The smallest graph

```json
{
  "graph": "standing",
  "layers": [
    { "name": "base", "timeline": "world", "states": { "idle": { "clip": "idle", "loop": true } } }
  ]
}
```

## Top level

| Field | Type | Default | Meaning |
| --- | --- | --- | --- |
| `graph` | string | required, not empty | The graph's name. Load and binding errors start with it. |
| `params` | object of name → `"f32"`, `"bool"` or `"foot"` | none | The inputs the game sets. File order is kept. |
| `masks` | object of name → [mask](#masks) | none | Bone weights a layer can use. |
| `blends` | object of name → [blend](#blends) | none | Named blends that blend points can refer to. |
| `layers` | array of [layers](#layers) | required, at least one | Evaluated in order; later layers go over earlier ones. |
| `foot_lock` | `{ "ease": seconds, "enabled": bool }` | `ease` 0.065, `enabled` true | Foot locking and placement on the locomotion layer; `"enabled": false` turns both off. `ease` is how long a locked foot takes to ease free. It must be finite, and is raised to 0.060 at least. A foot placement preset's `ReleaseSeconds`, when set, replaces it. |
| `look` | `{ "chain": [bones], "shares": [numbers], "max_deg": degrees }` | no look-at | The bones that turn toward `look_at` targets, each taking its share of the turn, up to `max_deg`. `chain` and `max_deg` are required. `chain` must not be empty; `max_deg` is finite and at least 0; `shares`, when given, has one finite, non-negative number per bone and a positive sum. Without `shares` the bones share equally. A rig turns the chain only when its `RigConfig::look` is true. |
| `springs` | object of name → [spring preset](#springs) | none | Presets that `RigConfig::springs` can name. |
| `lean` | object of name → [lean preset](#lean) | none | Procedural bob, sway and lean presets that `RigConfig::lean` can name. |
| `lean_fallback` | object of name → [lean preset](#lean) | none | More presets `RigConfig::lean` can name, and the one (`default`) the procedural start and stop fallbacks use when the rig names none. |

## Parameters

A parameter is a number the game sets with `RigMut::set_param` (or `set_foot_param` for a foot). `Anim::param(graph,
name)` looks one up once at start-up; a name the graph does not declare gives an id that `set_param` ignores.

| Kind | Values | Set with |
| --- | --- | --- |
| `f32` | any finite number; a non-finite value is ignored | `set_param(id, value)` |
| `bool` | false or true; `set_param` stores any non-zero value as true | `set_param(id, 0.0 or 1.0)` |
| `foot` | left or right | `set_foot_param(id, Foot::Left or Foot::Right)` |

Every parameter starts at zero: 0, false, left. A value stays until the game changes it.

Four `f32` names also feed the engine's own work. A graph does not need any of them; when one is missing the
engine measures the value from how the rig's root moves between updates. One declared with a kind other than
`f32` counts as missing.

| Name | Unit | Used for |
| --- | --- | --- |
| `speed` | metres per second; below 0 counts as 0 | speed warp, procedural lean, foot placement |
| `accel` | metres per second squared, along the facing | procedural lean |
| `move_angle` | degrees from the facing | foot placement's direction of travel |
| `turn_angle` | degrees | the `procedural_pivot` fallback's target; without it, the direction of travel |

## Conditions

Transitions and exits test a condition, a short expression compiled when the graph loads. It must come out as a
boolean.

| Form | Meaning |
| --- | --- |
| `speed`, `alive` | a parameter's value |
| `0.3`, `-2`, `1e3` | a number: digits with an optional `.` and exponent. A negative exponent is not read (`1e-3` is an error); write `0.001`. |
| `true`, `false` | a boolean |
| `!alive` | not; binds tighter than any binary operator |
| `-angle` | minus a number |
| `abs(move_angle)` | absolute value of a number |
| `( ... )` | grouping |
| `a < b`, `<=`, `>`, `>=` | compare two numbers |
| `a == b`, `a != b` | compare two values of the same kind: two numbers, two booleans or two feet |
| `a && b` | and |
| `a \|\| b` | or |

Precedence from loosest to tightest: `||`, `&&`, `==` and `!=`, the four comparisons, then `!` and `-`. Operands
are type-checked: `speed && alive` is an error. There is no literal for a foot, so a foot parameter can only be
compared with another foot parameter. A condition has at most 64 operations and 32 levels of nesting. A condition
that always holds is `true`.

## Layers

| Field | Type | Default | Meaning |
| --- | --- | --- | --- |
| `name` | string | required, not empty | Unique in the graph. `Anim::layer(graph, name)` finds it. |
| `timeline` | `"world"` or `"rig"` | required | The clock the layer runs on. `rig` is the rig's own timeline, which hit-stop can hold; `world` is not held. A layer named `base` must use `world`. |
| `states` | object of name → [state](#states) | none | The layer's states, in file order. |
| `transitions` | array of [transitions](#transitions) | none | |
| `initial` | state name | the first state | The state the layer starts in. |
| `driven` | bool | false | The layer has no states and plays only what the game plays on it. A driven layer must have no states and no transitions; a layer that is not driven must have at least one state. |
| `mask` | mask name | every bone at weight 1 | The bone weights the layer is blended with. |
| `additive` | bool | false | The layer adds its clip's difference from the clip's first frame to the layers under it, instead of replacing them. |
| `flinch` | bool | false | On an additive layer, lowers the shortest blend from 0.1 to 0.05 seconds, for hit reactions: a transition in the file may be as short as 0.05, and at run time blends are raised to 0.05 instead of 0.1 while the locomotion layer is not idle. While it is idle (its state is `idle`, it holds a clip, or it has stopped playing) blends on the layer are raised to 0.1 as on any other. A layer named `additive` counts as a flinch layer. |

**Order.** The rig starts each update from the model's rest pose and blends each layer over the result in file
order, at the layer's weight, through its mask. An additive layer adds instead.

**The locomotion layer** is the layer named `base`, or the first layer when none is named that. Its states drive
foot locking and placement, procedural lean and the procedural fallbacks, and it cannot hold an empty state. A
state in it that nothing leads out of must keep playing (see [What binding checks](#what-binding-checks)).

**Playing clips from code.** `RigMut::play(layer, clip, &Play { .. })` works on any layer. On a driven layer it
fades the layer in; on a layer with states it overrides the current state until the clip ends (a clip played with
`looped: true` never ends), then hands the layer back to that state. While a played clip overrides a layer its
transitions are not tested. `Play::blend` (default 0.1) is the fade-in time, raised to 0.1 seconds at least, or to
0.05 on an additive flinch layer while the locomotion layer is not idle (see `flinch`). A `speed` of 0 holds the
clip at `start`. `RigMut::stop(layer, seconds)` fades a driven layer out, and returns a layer with states to its
initial state; `seconds` is raised the same way. A played clip that does not loop fades a driven layer out when it
ends, so the layer shows nothing.

### Masks

```json
{ "upper": { "root": "spine", "exclude": ["arm_r"], "falloff": 1.0 } }
```

| Field | Type | Default | Meaning |
| --- | --- | --- | --- |
| `root` | bone name | none | The mask covers this bone at weight 1 and its descendants. Without `root` the mask covers every bone. |
| `exclude` (or `exclusions`) | array of bone names | none | These bones and all their descendants get weight 0. |
| `falloff` | number from 0 to 1 | 1 | Each generation below `root` gets the weight of its parent times `falloff`. Ignored without `root`. |

The example covers the spine, head and left arm, and leaves out the hips and the right arm.

## States

Each state plays one source: a clip, a pair of foot variants, a blend, or nothing. A state with `fallback` may
have no source.

| Field | Type | Default | Meaning |
| --- | --- | --- | --- |
| `clip` | clip name, or array of clip names | none | The clip to play. With an array, the first name the model has is used. |
| `variants` | `{ "foot_l": names, "foot_r": names }` | none | Two clips, one for each lead foot; both sides are required, and each is a name or an array as for `clip`. Needs `pick`. |
| `pick` | `"planted_foot"` | none | Choose the variant by the foot that is planted when the state is entered. Required with `variants`, not allowed without. |
| `pick_param` | foot parameter name | none | Choose the variant by this parameter instead of the planted foot. Needs `pick` or the `procedural_dash` fallback. |
| `blend1d` | [blend](#blends) | none | Blend clips by a number parameter. |
| `empty` | bool | false | Play nothing (see [Empty states](#empty-states)). |
| `loop` | bool | the clip's sidecar `loop` flag, else false | Whether the clip loops. |
| `hold_last` | bool | false | Keep showing the last frame when the clip ends. Without it (and without `idle`), a state that does not loop and that nothing leads out of fades its layer out when its clip ends (see [When a clip ends](#when-a-clip-ends)). |
| `root_motion` | bool | false | Extract translation and yaw from bone zero. See [Root motion](#root-motion). |
| `reverse` | bool | false | Play the clip backwards, starting from its end. |
| `rate` | number above 0 | 1 | Playback rate. |
| `speed_warp` | bool | false | Set the rate from the `speed` parameter (or the measured speed): speed divided by the clip's ground speed, kept within 0.8 to 1.25. The ground speed is the sidecar's `cycle_speed`, else measured from the clip's foot contacts; the warp applies when it is above 0.05 m/s, and then replaces `rate`. |
| `max_cycle_hz` | number above 0 | none | For a looping clip, cap the rate so the clip plays at most this many cycles per second. |
| `orient_warp` | `{ "param": number parameter, "max_deg": 0 to 60 }` | none | Turn the lower body toward the parameter's angle in degrees, up to `max_deg` (and the foot placement preset's `MaxYaw`), while moving faster than 0.3 m/s. Both fields are required. It works on the locomotion layer, with foot placement. |
| `contacts` | bool | true | Report the clip's foot contacts. False stops this state from locking feet. |
| `idle` | bool | true for a state named `idle`, else false | The character is standing still: foot placement supports it as standing, the shortest additive flinch blend stays at 0.1 seconds, and, as with `hold_last`, the state keeps its last frame when its clip ends, so on the locomotion layer it may end without leading anywhere. |
| `fidgets` | clip name, or a pattern with one `*` | none | Six seconds into the state, play the first clip whose name matches once, then go back to the state's clip; six seconds after each fidget ends, play the next one. Matching clips are taken in the model's clip order. A name without `*` matches only that clip. `start*end` matches every clip whose name starts with `start` and ends with `end`, so `idle_fidget_*` matches `idle_fidget_1` and `idle_fidget_stretch`. Only the first `*` is a wildcard: in `a*b*c` the second `*` must appear in the clip name as a `*`. A pattern that matches no clip plays no fidgets. |
| `fallback` | `"procedural_start"`, `"procedural_stop"`, `"procedural_pivot"`, `"procedural_dash"` or `"rest"` | none | What to do when the state's clips are missing from the model (see below). |
| `fallback_clip` | clip name or names | none | A clip to play under the procedural fallback. Needs `fallback`. |
| `min_seconds` | seconds, 0 or more | 0 | How long the state plays before its own transitions and exits are tested. Wildcard transitions do not wait. |
| `exits` | array of [exits](#exits) | none | Ways out of the state at a marker or at the clip's end. |
| `exit` | one exit | none | The older single-exit form. A state has `exit` or `exits`, not both. |

### How a state picks its clip

- **`clip`** plays one clip. An array is a fallback list: `["{unit}_idle", "idle"]` plays the unit's own idle
  when the model has it, else the shared one. Binding fails if no name in the list is in the model and the state
  has no `fallback`.
- **`variants`** holds two clips, chosen when the state is entered: the planted foot's clip with
  `pick: "planted_foot"`, or the clip for the foot in `pick_param`. When the model has only one of the two, the
  other side plays it mirrored. Binding fails if neither side resolves and there is no `fallback`.
- **`blend1d`** blends clips by a parameter (see [Blends](#blends)). Every clip in it must be in the model.
- **`fallback`** keeps a character without its full clip set moving. When no clip resolves, the state plays
  `fallback_clip` if given, else holds the rest pose, and the engine adds procedural motion:
  `procedural_start` and `procedural_stop` lean the body into a start or a stop, `procedural_pivot` turns toward
  `turn_angle`, `procedural_dash` poses the legs for a dash, and `rest` adds nothing. In a procedural state an
  exit in `exits` that names a marker never fires; the others, and an `exit` of the older form, fire after 0.28
  seconds (`procedural_start`) or 0.12 seconds (the other fallbacks).
- **`empty`** plays nothing.

### When a clip ends

A clip that does not loop plays once. What happens at its end depends on what leads out of the state, that is,
whether it has an exit or a transition from it (or from `"*"`) to another state:

- **Something leads out.** The clip holds its last frame until a transition or exit fires. An exit without a
  marker fires at the clip's end.
- **Nothing leads out, on the locomotion layer.** Binding fails, unless the state's clip loops or the state sets
  `hold_last` or `idle`, which hold the last frame. A state with a `fallback` fails too, unless it sets
  `hold_last` or `idle`.
- **Nothing leads out, on another layer.** The layer fades out over 0.1 seconds when the clip ends, unless the
  state sets `hold_last` or `idle`, which hold the last frame with the layer showing.

## Blends

A blend mixes clips by one `f32` parameter. It appears as a state's `blend1d` or as a named entry in `blends`.

```json
{ "param": "speed", "points": [[0.0, "idle"], [1.5, "walk"], [4.0, "run"]] }
```

`param` and `points` are required. `param` is an `f32` parameter. `points` is a list of at least one `[value,
point]` pair, with finite values in strictly increasing order. At a value between two points the blend mixes those
two by distance: at a speed of 0.75 this one is half `idle` and half `walk`. Below the first point it plays the
first, above the last it plays the last.

A point is one of:

| Point | Meaning |
| --- | --- |
| `"name"` | In order: a state of the same layer with a `blend1d` (nested), a named blend in `blends` (nested), a state of the same layer with a `clip` that resolves (its clip), or a clip of that name in the model. |
| `{ "clip": names, "cycle_offset": 0 to 1, "playback_scale": above 0 }` | A clip, or the first of a list that resolves. `cycle_offset` (default 0) shifts where in its cycle the clip is; `playback_scale` (default 1) is how many of its cycles it plays per cycle of the blend. |
| `{ "blend": "name" }` | A named blend from `blends`. If a point reads as a clip, the clip takes precedence. If its `clip` does not read as a clip point, the engine tries `blend`. |

All the clips in a blend run on one shared cycle, so a walk and a run with their feet in the same place at the
same fraction of the cycle stay in step as the mix changes. The cycle runs at the length of the clip with the
largest weight; clips of different lengths change pace where that clip changes, halfway between two points.
`LayerView::blend()` lists every clip with a weight above zero.

### Direction by speed

A blend whose points are blends is a grid. Here `angle` picks a direction and `speed` how fast, so each update
mixes up to four clips with bilinear weights. At an angle of 45 degrees and a speed of 1 it is a quarter each of
`idle` and `walk` from the forward blend, and of `idle` and `walk_right` from the right blend.

```json
{
  "graph": "strafe",
  "params": { "angle": "f32", "speed": "f32" },
  "blends": {
    "left": { "param": "speed", "points": [[0.0, "idle"], [2.0, "walk_left"]] },
    "forward": { "param": "speed", "points": [[0.0, "idle"], [2.0, "walk"]] },
    "right": { "param": "speed", "points": [[0.0, "idle"], [2.0, "walk_right"]] }
  },
  "layers": [
    {
      "name": "base",
      "timeline": "world",
      "states": {
        "move": {
          "loop": true,
          "blend1d": {
            "param": "angle",
            "points": [[-90.0, { "blend": "left" }], [0.0, { "blend": "forward" }], [90.0, { "blend": "right" }]]
          }
        }
      }
    }
  ]
}
```

Each row of the grid can have its own speed points. Nesting goes at most eight levels deep, and a blend may not
refer back to itself. Each state's expanded blend tree may contain at most 65,536 points. Count every
point in the state's own blend and every referenced blend, once per occurrence, including references
themselves. The loader checks the count before binding builds the tree.

### Decision for direction by speed

Keep nested 1D blends for this grid. For angle fraction `a` and speed fraction `s`, the four
weights in point order are `(1-a)(1-s)`, `(1-a)s`, `a(1-s)` and `as`. This gives independent control
of speed and direction without choosing a triangle diagonal. The existing checker binds the named
rows and checks their parameters and clips.

The test `direction_grid_keeps_phase_across_different_stride_lengths` runs the file above. At
22.5° and 1.5 m/s the four weights are 3/16, 9/16, 1/16 and 3/16. After 0.25 s the one-second
forward stride is dominant and the head track reads phase 0.25. Turning to 67.5° makes the
two-second right stride dominant. Another 0.5 s takes the head to phase 0.5 on the mixed pose.
After wrapping, the clamped right edge gives exactly the direct clip pose.

This decision covers ordered rows. For a full circle repeat the back row at both −180° and +180°
and wrap the input angle. An unstructured scatter of velocity samples would need a separate
interpolation rule. There is no `blend2d` field.

## Transitions

```json
{ "from": "idle", "to": "move", "when": "speed > 0.1", "blend": 0.2 }
```

`from`, `to` and `when` are required, and either `blend` or `immediate`. A transition that always applies says `"when": "true"`.

| Field | Type | Meaning |
| --- | --- | --- |
| `from` | state name or `"*"` | The state the transition leaves. `"*"` is any state. |
| `to` | state name | The state it enters. |
| `when` | [condition](#conditions) | When it applies. |
| `blend` | seconds | How long the change blends. At least 0.1 (0.05 on an additive flinch layer); a shorter blend is an error at load, not a clamp. On a flinch layer a 0.05 blend is raised to 0.1 while the locomotion layer is idle (see `flinch`). |
| `immediate` | `true` | Cut to the state instead: it shows in the same update with no blend. Leave out `blend`. |

After an immediate transition the layer looks again in the same update: transitions from `"*"` first, then those
from the state it cut to when that state has no `min_seconds`. So a row of immediate transitions passes through
several states at once. The states in between show nothing, fire no markers and give no root motion. An ordinary
transition ends the row, and blends from the last pose shown. The row enters each state at most once per update,
also the one it started in, so conditions that hold in a ring cannot hang it.

Each update, a layer that is not overridden by a played clip looks for one change, in this order:

1. Transitions from `"*"`, in file order. They apply in any state and do not wait for `min_seconds`.
2. Once the state has played `min_seconds`: transitions from the current state, in file order.
3. Then the state's exits, in order.

The first that applies is taken. A transition never re-enters the state it is in, so a state cannot restart
itself; a one-shot that must replay goes out to another state and back. Nothing changes on an update with no
elapsed time, on the update that a play or stop command arrives, or on the update that a played clip ends.

While a layer is showing, every play and every state change but an immediate one starts an inertial blend: the
layer's pose eases from where it was over the blend time, so a change does not pop.

### Travelling to a state

`RigMut::travel(layer, "state")` sends a layer to a state over the fewest transitions and exits. It ignores their
conditions and uses their blends. Each state on the way shows for its `min_seconds` and until the blend into it has
ended, and the layer takes no other transition before it arrives, not even one from `"*"`. `travel` returns false when
no way leads there. `LayerView::destination()` names the goal until the layer reaches it. A play, a stop or another
`travel` ends the journey.

## Exits

An exit leaves a state when its clip reaches a point, rather than when a parameter changes.

```json
{ "marker": "release", "to": "none", "when": "alive", "sync": "phase" }
```

| Field | Type | Meaning |
| --- | --- | --- |
| `to` | state name | Required. The state to enter. |
| `marker` | marker name | Leave when the clip passes this marker. Without it, leave when the clip ends (or, for a looping clip, when it wraps). |
| `when` | condition | Leave only while this also holds. |
| `sync` | `"phase"` or `"marker"` | Where the next clip starts. `phase` enters it at the same point of the stride (the clip's `run_phase`, else the point that matches the planted foot); `marker` enters it at the same marker, which requires `marker`. When the next clip does not have that marker, it starts at its beginning (at its end when its state plays in `reverse`). Without `sync`, the next clip starts at its beginning. |

An exit blends over 0.1 seconds. Markers are the `events` of the model's animation sidecar (`<model>.anim.json`).
An exit is tested against the clip the state is playing: a single clip, the variant that was picked, or the clip
with the largest weight in a blend. In `exits`, a marker that clip does not have never fires while it plays, and
binding does not report it; `amper anim-graph` warns about it, for each clip of the state that lacks it. The older
`exit` form checks at binding that every clip the state can play has its marker, fires on the first update at or
past the marker rather than when the clip crosses it, and never leaves a looping clip at its end.

## Empty states

A state with `"empty": true` plays nothing. While a layer is in it, the layer fades out over the blend of the
transition that entered it, holding the last pose it showed, and the layers under it show through. Leaving it
fades the layer back in. A layer whose initial state is empty starts with weight 0. A played clip on that layer
fades it in and, when the clip ends, fades it out again; `stop` does the same.

This is how a layer plays a one-shot over the body and then gets out of the way: an empty `none` state, a
transition into the action, and an exit back to `none`.

An empty state takes only one other field, `min_seconds`: how long the layer stays in it before its
transitions are tested. Setting any of `clip`, `variants`, `pick`, `pick_param`, `blend1d`, `fallback`,
`fallback_clip`, `rate`, `max_cycle_hz`, `orient_warp`, `speed_warp`, `loop`, `hold_last`, `root_motion`, `reverse`, `contacts`,
`idle`, `fidgets`, `exit` or `exits` is an error at load; `speed_warp`, `hold_last`, `root_motion`, `reverse` and `idle` count
only when true, `exits` only when it is not empty, and every other field counts whatever its value. An empty
state has no clip to reach a marker or an end, so transitions are the only way out of it. It cannot be on the
locomotion layer (`base`, or the first layer when none is named that), which always poses the whole body.

## Root motion

Set `"root_motion": true` on a nonempty state whose first skeleton bone carries travel. The layer
returns the change in XYZ metres in the clip’s fixed model axes and the signed turn in radians around
+Y. It restores the root’s rest translation and removes yaw relative to rest, keeping pitch and roll.
It reads actual tracks. A sidecar `root_travel` alone gives zero. Use a dedicated root above the hips
if vertical bob should stay in the pose.

Read `LayerView::root_motion()` once after each update. Entry, seeks and skipped frames produce no new
clip travel. Reverse, repeated wraps and the clamped final sample count only the interval played.
Seeking an extracting blend sets the dominant clip time and realigns its shared clock.
Blend leaves use their own offsets and scales on the common clock, with current weights applied to
deltas. A transition linearly blends the last outgoing velocity into incoming travel over its blend
time. Disabled states and direct plays contribute zero incoming motion. Layer weight and masks do
not scale this value. The game chooses which layers to apply and handles collision.

## Strike windows and reactions

[The humanoid graph](https://github.com/alaarab/amper/blob/engine/tests/motion/humanoid.graph.json) uses the sidecar’s `strike` pair
on the attack clip. Both endpoints are inclusive zero-based frames at sidecar fps. After an update
`Anim::motion(rig).unwrap().strike` is true if any playing layer samples inside its interval.
This is a sampled flag. A large step can skip a short interval. Use a marker for a crossing event.
See `humanoid_actions_from_the_book` in the graph tests for the parameter sequence and pose checks.

## A layered example

```json
{
  "graph": "layered",
  "params": { "speed": "f32", "alive": "bool" },
  "masks": { "arms": { "root": "spine", "exclude": ["head"] } },
  "layers": [
    {
      "name": "base",
      "timeline": "world",
      "states": {
        "idle": { "clip": "idle", "loop": true },
        "walk": { "clip": ["stride", "walk"], "loop": true, "min_seconds": 0.2 },
        "down": { "clip": "idle", "hold_last": true }
      },
      "transitions": [
        { "from": "idle", "to": "walk", "when": "speed > 0.25 && alive", "blend": 0.15 },
        { "from": "walk", "to": "idle", "when": "speed <= 0.25", "blend": 0.15 },
        { "from": "*", "to": "down", "when": "!alive", "blend": 0.2 },
        { "from": "down", "to": "idle", "when": "alive", "blend": 0.3 }
      ]
    },
    { "name": "action", "timeline": "rig", "mask": "arms", "driven": true },
    { "name": "additive", "timeline": "rig", "additive": true, "driven": true }
  ]
}
```

`walk` plays `stride` when the model has it and `walk` otherwise. `action` and `additive` have no states: the game
plays a swing on `action` and a hit reaction on `additive`, which runs on the rig's timeline so hit-stop holds it.

## Rig presets

A rig can add three kinds of procedural motion on top of its clips. Each is chosen per rig, by name, in the
`RigConfig` passed to `add_rig`, so one graph serves characters of different builds:

```rust,ignore
let rig = anim.add_rig(model, graph, &RigConfig {
    lean: Some("Brisk".into()),
    springs: Some("wobble".into()),
    foot_placement: Some("ogre".into()),
    ..RigConfig::default()
});
```

The graph reader requires the JSON fields of every lean preset and spring chain, even unused ones.
For example, a chain missing `bend` fails at load. Loading the separate foot placement table checks
numerical limits for `Default` and every unit, so an unused unit with `Reach: 0` also fails immediately.

At `add_rig`, the engine validates the selected lean values, checks the selected spring chains and
resolves the selected foot placement bones. Without a named lean preset it validates
`lean_fallback.default` when present, even if the rig never plays a procedural stop.
`amper anim-graph` uses the same rules for `--lean`, `--springs` and `--foot-placement`. Lean
and foot placement need the rig's model to have legs it can find (see [Foot placement](#foot-placement)); without
them a rig has no lean and no foot placement, and its springs still run.

The graph below has one lean preset and one spring preset:

```json
{
  "graph": "dressed",
  "lean": {
    "Brisk": {
      "Bob": 0.15, "Sway": 0.1, "Chest": 12,
      "StopPitch": 14, "StopTime": 0.35, "StopReach": 0.18, "StartReach": 0.14
    }
  },
  "springs": {
    "wobble": {
      "chains": [
        { "joints": ["spine", "head"], "stiffness": 60, "damping": 8, "bend": 25, "gravity": [0, 0, -2], "drag": 0.02 }
      ]
    }
  },
  "layers": [
    { "name": "base", "timeline": "world", "states": { "idle": { "clip": "idle", "loop": true } } }
  ]
}
```

### Lean

A lean preset moves the pelvis and pitches the torso (the bones foot placement uses) as the character moves,
starts and stops. Its seven fields are all required, with these exact capitalised names, and each is a finite
number, 0 or more.

| Field | Unit | Meaning |
| --- | --- | --- |
| `Bob` | 0.1 metre | The pelvis rises by up to 2 × `Bob` × 0.1 metres, twice each cycle of the locomotion clip. |
| `Sway` | 0.1 metre | The pelvis sways sideways by up to `Sway` × 0.1 metres each way, once each cycle. |
| `Chest` | degrees | The torso pitches forward by up to this much as the character speeds up, back as it slows. It reaches the full angle at an acceleration of 20 m/s² along the facing (the `accel` parameter, else measured). |
| `StartReach` | metres | While the locomotion layer plays a `procedural_start` fallback, the pelvis moves forward by up to this much: most at 0.071 seconds, back to nothing by 0.28 seconds. |
| `StopReach` | metres | While it plays a `procedural_stop` fallback, the pelvis moves back by up to this much. |
| `StopPitch` | degrees | During that stop, the pelvis pitches by up to this much. |
| `StopTime` | seconds, above 0.071 | Duration of the reach and pitch envelope, which peaks a third of the way in. An unconditional end exit can leave a procedural stop after 0.12 seconds even when `StopTime` is 0.44. |

`Bob` and `Sway` grow with speed, to their full size at 4.3 m/s. They and `Chest` apply only with a preset the
rig names. Without one, the rig uses `lean_fallback`'s `default` for the start and stop motion alone.

`RigConfig::lean` names a preset in `lean`, else in `lean_fallback`. Without either table, unnamed rigs get no procedural lean.

Errors, after `graph "<name>": `:

```text
lean preset "Brisk" is in neither "lean" nor "lean_fallback"
lean preset "Brisk": "Bob" must be a finite number, 0 or more
lean preset "Brisk": "StopTime" must be above 0.071 seconds
lean_fallback preset "default": "StopTime" must be above 0.071 seconds
```

The last is checked for every rig that names no lean preset, when the graph's `lean_fallback` has a `default` entry. A preset that leaves out a field fails at load with the JSON parser's `missing field`
message.

### Springs

A spring preset makes bones trail and settle, like a tail, a cape or an ear. It has one field, `chains`, an array
of chains:

| Field | Type | Default | Meaning |
| --- | --- | --- | --- |
| `joints` | array of bone names | required | The bones that swing. Each after the first must be a child of the one before it. |
| `stiffness` | number, 0 or more | required | How hard each bone is pulled back to its animated rotation, per second squared. |
| `damping` | number, 0 or more | required | How fast its swing dies away, per second. |
| `bend` | degrees, 0 or more | required | The most a bone may turn away from its animated rotation. |
| `gravity` | `[x, y, z]`, finite | `[0, 0, 0]` | A steady push. |
| `drag` | number, 0 or more | 0 | How much the character's acceleration swings the bones. |

Each bone of a chain swings on its own, by the same numbers, as a rotation added to its animated one in the
bone's own space. The push is the up axis crossed with `gravity` − `drag` × a, where a is the character's
acceleration along its facing, as a vector on the model's forward axis; so `gravity` leans the bones one way all
the time, and `drag` swings them as the character speeds up and slows down. Each update divides its duration
`dt` in seconds into `ceil(dt × 120)` equal substeps, clamped to 1–32 steps.
At 100 fps the springs take two 5 ms steps per update. At 1 fps they take 32 steps.

Errors, after `graph "<name>": spring preset "<name>": `, except the first:

```text
graph "dressed": spring preset "cape" is not in "springs"
chains[0]: "stiffness" must be a finite number, 0 or more
chains[0]: "gravity" must be three finite numbers
chains[0]: no bone named "tail_01" in the model
chains[0]: joint "head" is not a child of "arm_l", the joint before it
```

### Foot placement

Foot placement plants the feet on the ground, keeps locked feet still, and lowers the pelvis so they reach. It
needs to know the character's legs. A rig whose `RigConfig::foot_placement` is unset finds them by itself: the
ankles are the animation sidecar's `feet` (default `foot_l` and `foot_r`), the knee and hip are the ankle's parent
and grandparent. The pelvis is the left hip's parent (the right hip may have a different parent).
The toes are the sidecar's `toes` (default `ball_l`, `ball_r`, or
the ankle when missing) and the torso is `spine_01`. If any of those is missing the rig has no foot placement and
no lean, and that is not an error.

While a later layer that is not additive shows the legs (a weight of at least 0.5 at both ankles), the contact marks
of its clip decide which foot stands, once that foot is within 1 cm of the clip's floor. A foot more than half a leg
away from its place lets go until the character stops or the mark ends. Without marks the contacts of the locomotion
layer go on, except for a foot that the clip lifts by more than 8 cm above its own floor or moves by more than half a
leg. A foot that came down under such a layer returns to the locomotion layer's stance while the layer fades out,
unless the character moves.

A game whose rigs name their legs differently loads a foot placement file once, before adding rigs, with
`Anim::load_foot_placement_presets(&DataPath)`. It replaces the table for the rigs added after it. Each rig then
names a unit of the table in `RigConfig::foot_placement`:

```json
{
  "FootPlacement": {
    "Default": { "Pelvis": "hips", "Torso": "spine" },
    "Units": {
      "ogre": { "MaxStride": 1.3, "MaxPelvisDrop": 0.2, "ReleaseSeconds": 0.09 },
      "imp": { "MaxYaw": 30, "MinStride": 0.6, "Reach": 0.95 }
    }
  }
}
```

`FootPlacement` is required; `Default` and `Units` are optional. Every field of a preset is optional. A unit's
missing field takes `Default`'s, and `Default`'s missing field takes the built-in value below. A rig that names
a unit the table does not have uses `Default`. The capitalised names are exact.

| Field | Type | Built-in | Meaning |
| --- | --- | --- | --- |
| `Pelvis` | bone name | `pelvis` | The bone the legs hang from; lean moves it and foot placement lowers it. |
| `Torso` | bone name | `spine_01` | The bone lean pitches. It must be below the pelvis. |
| `Left`, `Right` | `{ "Hip", "Knee", "Ankle", "Toe" }`, bone names | `thigh_l`, `calf_l`, `foot_l`, `ball_l` (`_r` on the right) | The leg. The knee is a child of the hip, the ankle a child of the knee, the toe anywhere below the ankle, and the hip anywhere below the pelvis. A leg's missing bone takes `Default`'s for that side. |
| `MaxYaw` | degrees, 0 to 60 | 60 | With foot placement enabled and speed above 0.3 m/s, `orient_warp` limits lower-body rotation to the smaller of this and the state's `max_deg`. |
| `MinStride`, `MaxStride` | above 0 and at most 1; 1 or more | 0.45, 1.55 | With foot placement and `speed_warp` enabled, speed above 0.3 m/s and effective pose speed above 0.05 m/s, the stride ratio eases toward speed divided by effective pose speed, clamped to these limits. Effective pose speed includes playback rate and blend clip scale. |
| `MaxPelvisDrop` | metres, 0 or more | 0.13 | How far the pelvis may drop so both feet reach the ground. Scaled by the rig's size (the root's Y scale). |
| `Reach` | above 0 and at most 1 | 0.99 | How far a leg may stretch, as a share of its length. |
| `ReleaseSeconds` | seconds above 0 | the graph's `foot_lock.ease` | How long a locked foot takes to ease free; raised to 0.060. |

Errors from `load_foot_placement_presets`, after the file's path:

```text
FootPlacement Default: "MaxYaw" must be from 0 to 60 degrees
FootPlacement Units "ogre": "MinStride" must be above 0 and at most 1
FootPlacement Units "ogre": "MaxStride" must be a finite number, 1 or more
FootPlacement Units "ogre": "MaxPelvisDrop" must be a finite number of metres, 0 or more
FootPlacement Units "ogre": "Reach" must be above 0 and at most 1
FootPlacement Units "ogre": "ReleaseSeconds" must be a finite number above 0
```

Errors at `add_rig`, after `graph "<name>": foot placement preset "<unit>": `:

```text
no bone named "pelvis" in the model
Torso "spine_01" is not below the pelvis, "pelvis"
Left: Knee "calf_l" is not a child of the hip, "thigh_l"
Right: Ankle "foot_r" is not a child of the knee, "calf_r"
Left: Toe "ball_l" is not below the ankle, "foot_l"
Right: Hip "thigh_r" is not below the pelvis, "pelvis"
```

## What binding checks

Binding resolves names against one model and fails on the first problem:

- Each state's clip or variants resolve, unless the state has a `fallback`. Every point of a blend resolves,
  with or without a `fallback`.
- A `fallback_clip` resolves.
- An `exit` (the older form) with a `marker`: every clip the state can play has that marker.
- A mask's `root` and `exclude` bones exist, and its `falloff` is between 0 and 1.
- The `look` chain's bones exist.
- On the locomotion layer, a state that nothing leads out of must keep playing (see
  [When a clip ends](#when-a-clip-ends)).
- At `add_rig`, the [rig presets](#rig-presets) the rig's `RigConfig` names exist and bind.

Some examples of the errors:

```text
graph "figure": state upper.wave: no clip named "wave" in the model
graph "figure": state base.idle: none of the clips "knight_idle", "idle" is in the model
graph "figure": state base.move: blend point: no clip named "jog" in the model
graph "figure": state base.move: blend point "jog" is neither a clip in the model, a blend, nor a state of layer base with a clip that resolves
graph "figure": state base.attack: exit marker "impact" is missing from clip "swing"
graph "figure": state base.start: fallback_clip: no clip named "lean_in" in the model
graph "figure": state base.down: nothing leads out of it and its clip does not loop, and the locomotion layer must keep playing; set "loop", "hold_last" or "idle", or add an exit or a transition from it
graph "figure": mask "upper" on layer upper: no bone named "chest" in the model
graph "figure": mask "upper" on layer upper: "falloff" must be between 0 and 1
graph "figure": look chain: no bone named "neck" in the model
```

## Load errors

A file that breaks one of these rules fails `load_graph`, whatever model it is used with. The checks run in this
order and stop at the first that fails: the top level, `look`, the named blends, then each layer in file order
(the layer itself, its `initial`, its transitions, its states, and last whether every state can be reached).

JSON syntax, type and missing-field errors come first. They include the path and the parser's message,
which can omit graph and state names even for a named graph missing `timeline` or a lean preset missing `Bob`.
After deserialization, semantic errors start with the path and `graph "<name>": `, then identify the place
and rule. An empty name gives just the path and `"graph" is empty: a graph needs a name`.

| Place | Messages |
| --- | --- |
| The graph | `"layers" is empty: a graph needs at least one layer` |
| `foot_lock` | `foot_lock: "ease" must be a finite number of seconds` |
| `look` | `look: "chain" is empty`; `look: "max_deg" must be a finite number of degrees, 0 or more`; `look: "shares" must give one number for each bone of "chain" (1 for 2)`; `look: "shares" must be finite numbers, 0 or more`; `look: "shares" must not all be 0` |
| A named blend | `blend "gait": ` and a [blend rule](#blend-rules) |
| A layer | `layers[1]: "name" is empty`; `layer "upper": another layer is also named "upper"`; `layer "upper": a driven layer cannot have states`; `layer "upper": it has no states; give it one, or set "driven": true`; `layer "upper": a driven layer cannot have transitions`; `layer "base": the layer named "base" must use the "world" timeline`; `layer "upper": mask "legs" is not in "masks"`; `layer "upper": initial state "wave" is not one of its states`; `layer "base": state "walk" cannot be reached from the initial state "idle": no transition or exit leads to it` |
| A transition | `transition base.idle -> walk: "blend" is 0.05 seconds; the shortest blend is 0.1` (`... the shortest blend on an additive flinch layer is 0.05`); `transition base.sit -> walk: "from": state "sit" is not in layer base`; `transition base.idle -> run: "to": state "run" is not in layer base`; `transition base.idle -> walk: condition "speed >": ` and a [condition rule](#condition-rules) |
| An exit | `state base.wave: exits[0] (to "rest"): state "rest" is not in layer base`; `state base.wave: exits[0] (to "idle"): condition "sped": ` and a condition rule; `state base.wave: exits[0] (to "idle"): sync "marker" needs a "marker" to sync on`. The older form reads `exit (to "rest")` in place of `exits[0] (to "rest")`. |
| A state | `state base.idle: ` and one of: `it sets more than one of "clip", "variants" and "blend1d"; a state plays one`; `it plays nothing: give it "clip", "variants", "blend1d" or "fallback"`; `"variants" needs "pick": "planted_foot"`; `"pick" needs "variants"`; `"pick_param" needs "pick" or the "procedural_dash" fallback`; `it sets both "exit" and "exits"; use "exits"`; `"min_seconds" must be a finite number, 0 or more`; `"rate" must be a finite number above 0`; `"max_cycle_hz" must be a finite number above 0`; `"fallback_clip" needs "fallback"`; `blend1d: ` and a blend rule; `"pick_param": parameter "speed" is declared "f32", but this needs "foot"`; `orient_warp: "param": parameter "turn" is not in "params"`; `orient_warp: "max_deg" must be between 0 and 60` |
| An empty state | `state upper.none: an empty state cannot be on the locomotion layer ("base", or the first layer when none is named that), which must always play something`; `state upper.none: an empty state cannot set "clip"; it takes only "min_seconds", and transitions lead out of it`; `state upper.none: "min_seconds" must be a finite number, 0 or more` |

### Blend rules

After `blend "<name>": ` or `state <layer>.<state>: blend1d: `:

```text
"param": parameter "spd" is not in "params"
"param": parameter "alive" is declared "bool", but this needs "f32"
"points" is empty: a blend needs at least one point
points[1]: the value is not a finite number
points[1]: 0 is not above the point before it, 1; point values must increase
points[0]: "cycle_offset" must be between 0 and 1
points[0]: "playback_scale" must be a finite number above 0
points[0]: blend "trot" is not in "blends"
blends nest more than eight levels deep, or refer back to themselves
expands to more than 65,536 points
```

### Condition rules

After `condition "<text>": `:

```text
"sped" is not a parameter, a number, true or false
expected a parameter, a number, true or false at the end
expected a parameter, a number, true or false at ")"
unexpected "alive" after the condition
it gives a number, not true or false
"&&" needs true or false on each side
">" needs a number on each side
"==" needs the same kind on each side, not a number and true or false
"!" needs true or false
"-" needs a number
a "(" has no closing ")"
abs(...) needs a number and a closing ")"
it has more than 64 operations
it nests more than 32 levels deep
```

## Checking a graph

```text
amper anim-graph GRAPH --model FILE [--sidecar FILE] [--var NAME=VALUE]...
    [--lean NAME] [--springs NAME] [--foot-presets FILE] [--foot-placement NAME]
    [--script FILE] [--seconds N] [--fps N] [--clips] [--markers] [--digest]
```

The command loads GRAPH against the model (a `.glb` with its `.anim.json` sidecar beside it or given with
`--sidecar`, or a `.zpak`, which holds its sidecar), substituting each `--var` as `load_graph` does. It prints the
model's bone and clip counts, the graph's parameters, layers, states and transitions, any warnings, which rig
presets it checks, and `binding: ok`.
A load, binding or script error is printed and the command exits non-zero; warnings do not fail it.

It warns about two things the engine accepts but that are almost always mistakes: an exit in `exits` whose marker
a clip of its state lacks (it does not fire while that clip plays), and an exit on a marker in a state none of
whose clips is in the model (the state plays its fallback, and the exit never fires). With `--foot-placement`, a
unit the table lacks is a warning too, since the rig then uses `Default`.

| Option | Meaning |
| --- | --- |
| `--lean NAME`, `--springs NAME`, `--foot-placement NAME` | Bind these [rig presets](#rig-presets), as a game's `RigConfig` names them. Without `--lean`, the rig checks `lean_fallback.default` when present. The report lists this fallback separately from named presets. |
| `--foot-presets FILE` | Check numerical limits for `Default` and every unit in this file, even without `--foot-placement`. |
| `--clips` | List the model's clips with their length, loop flag, root travel and markers. |
| `--script FILE` | Print initial layer states and subsequent state or on/off changes. These lines include current blend weights. Weight changes alone produce no line. |
| `--seconds N` | Run for more than 0 and at most 3600 seconds. Actions after the requested end produce a warning and never run, even if the last fixed update rounds up. The default is one second past the script's last line, at most 3600. |
| `--fps N` | Updates per second, 1 to 1000. Default 60. |
| `--markers` | With `--script`, print marker events from playback. |
| `--digest` | With `--script`, print one hash covering all evaluated poses. The hash is of the poses' float bits, so compare digests made by one build on one kind of machine: another CPU, OS or compiler can change it without any change in the graph. |

A script has one action per line, `#` starts a comment, and times are seconds from 0 to 3600:

```text
0.5 speed=1 wave=true     # set parameters: numbers, true/false (or 1/0), left/right
1.0 play upper wave loop  # play a clip on a layer, as a game's code would; "loop" is optional
2.0 stop upper            # stop it
```

A line the command cannot read fails before anything runs, with the script's path and the line:
`wave.script: line 1: expected a time from 0 to 3600 seconds: soon speed=1`. Then every line is checked against
the graph and the model, still before the first update: `script line 2: the graph declares no parameter "sped"`,
`script line 3: the graph has no layer "arms"`, `script line 4: the model has no clip "salute"`,
`script line 5: speed is a number, not fast`. A line timed after the run ends is a warning.

## Reading a layer at run time

`Anim::layer_view(rig, layer)` returns a `LayerView` of the last update, without allocating:

| Method | Returns |
| --- | --- |
| `state()`, `state_name()` | The current state's index in the layer and its name. `None` while a played clip overrides the layer, on a driven layer, and once a layer has faded out at the end of a state that leads nowhere. An empty state is reported while it is current. |
| `elapsed()` | Seconds in the current state; 0 in an empty state and once a layer has faded out. |
| `duration()` | Seconds left to play for a single clip that does not loop, from where it entered. |
| `weight()` | The layer's weight after this update's fades, 0 to 1. |
| `phase()`, `cadence()`, `speed()` | Where the clip is in its cycle, cycles per second, and the clip's ground speed at its playback rate. |
| `blend()` | Each clip of a blend with its weight. |
| `previous()` | The state the layer is blending out of, while the blend settles. |

`Anim::events()` lists the markers each layer crossed this update (`AnimEvent::Marker`) and the feet that touched
down (`AnimEvent::FootContact`).
An overflowing advance crosses no markers. The layer samples a new clip at its start or holds the current time.

## Root motion

The engine never moves a character. The game places the rig each frame with `RigMut::set_root`, from its own
simulation. When a model is imported, the horizontal travel of its topmost bone is taken out of every clip (height
is kept, so jumps stay) and recorded as the clip's `root_travel` in the animation sidecar; a looping clip's
`cycle_speed`, which speed warp uses, comes from it unless the sidecar sets one. `Anim::motion(rig)` reports where
the rig's root, hips and feet ended up each update, for measuring, not for moving the character.

## Changes and compatibility

New fields are added with a default that keeps older files behaving as before, and an engine ignores fields it
does not know. So a file written for a newer engine loads on an older one, without the new behaviour, only when
every new field it uses adds to something that is complete without it.

`empty` is not like that. An engine from before empty states ignores `"empty": true`, finds a state that plays
nothing and has no `fallback`, and rejects the file at load. A graph with an empty state needs an engine with
empty states or later (the CHANGELOG entry that adds `"empty": true`). An older engine that ignores `root_motion` leaves travel in the pose.

## Retarget pixel proof

The scene_pixels retarget_pixels test compares 64×64 unlit silhouettes from the same packed two-joint weights. At frames 0, 5 and 9 of walk and reach on each target, at most two pixels can differ by more than two channel values.

## Terrain sampling

A locomotion state with `"terrain": true` calls PoseHooks::ground_height for each pre-IK ball joint in world space. The default is false. Finite samples blend over foot_lock.ease (or the preset release time). Missing samples or leaving the state fade back to set_ground or the clip floor. Planted feet can follow lower ground within leg reach and the preset pelvis drop limit.

## Look smoothing

The optional look.half_life is a finite nonnegative number of rig seconds. Zero or omission keeps instantaneous tracking. Each half-life halves the remaining difference to the weighted, angle-limited rotation vector. Removing the target eases back to the authored pose.
