# Retargeting clips between humanoid rigs

`amper retarget` rewrites clips made for one humanoid rig so they play on another. It works on the
engine's own model and clip data (a `.glb` with its sidecar, or a `.zpak`), needs no Blender, and
writes ordinary clips for the target skeleton. The offline workflow ships plain clips per target. A game can also ship one source
set and solve it when loading each distinct target. Both paths play ordinary clips.

## The workflow

```sh
# 1. See how each rig maps onto the canonical humanoid. Fix any rig the automatic mapping
#    gets wrong with a profile file (below).
amper retarget map units/runner/runner.glb
amper retarget map units/brute/brute.glb --write-profile units/brute/brute.bones.json

# 2. Retarget the clips you want, renamed so they do not clash with the target's own clips.
amper retarget --source units/runner/runner.glb --target units/brute/brute.glb \
    --clip run=run_shared --clip idle=idle_shared --clip shot=shot_shared \
    --out units/brute/brute.shared.zpak

# 3. Pack the target with the retargeted clips merged in.
amper pack units/brute/brute.glb --clips units/brute/brute.shared.zpak --out-dir build/assets
```

The file `--out` writes is a clips-only pack: the target's skeleton, the retargeted clips and
their sidecar markers, with no meshes or textures. `amper pack --clips` adds its clips to the GLB
before packing, so the packed unit carries both its own clips and the shared ones. Pack refuses
the merge when the clips file was made for a different skeleton (bones, parents or rest pose
changed since the retarget), when its sample rate differs from the target's sidecar, or when a
clip name is already taken. Rerun step 2 after the target rig changes.

To give a unit a shared clip set, keep the clip set on one source model (a mocap-driven runner,
say), add the retarget and the `--clips` flag to the unit's build step, and refer to the new clip
names from the unit's animation graph as for any clip. Only the pack carries this merge. For a development build that loads the
original `.glb`, use the runtime path below.

Options:

| Option | Meaning |
| --- | --- |
| `--clip NAME[=NEW]` | Retarget this source clip, optionally renamed. Repeatable. Default: every clip. |
| `--source-sidecar`, `--target-sidecar` | The `.anim.json` or `.export-report.json` when it is not beside the `.glb`. The target sidecar's `fps` is the rate the clips are written at. |
| `--source-profile`, `--target-profile` | A bone-map profile for that rig. |
| `--source-sides-as-named`, `--target-sides-as-named` | Take that rig's left and right as named, though its legs look mirrored (below). |

The same inputs give byte-identical output on the same machine and build. That is what the
tests prove. When the clips are resampled to another rate, interpolation goes through the
platform's `sin` and `acos`, so two operating systems may differ in the last bit of a sample.

## Loading at runtime

Pass the JSON bytes written by `amper retarget map MODEL --write-profile FILE` for each rig.
Use `None` for automatic mapping. The source model can be an imported GLB or a clips-only
APAK with a skeleton. For a ready target managed by `Assets`, call this at load time.

```rust
let mut shared = amper_assets::RetargetSet::new(source, Some(source_json))?;
anim.register_retargeted(&assets, target_id, &mut shared, Some(target_json))?;
anim.validate_graph(target_id, graph)?;
let rig = anim.add_rig(target_id, graph, &Default::default());
```

Keep `shared` for subsequent targets. With a custom loader, pass
`shared.bind(&target, Some(target_json))?` to `anim.register_model` and keep the original
target for rendering. Binding returns animation data only. The target keeps its own clips.
All source names must be free, including in the target sidecar. Invalid profiles, missing
required bones and name collisions return errors before registration changes.

The set snapshots the source skeleton, clips and sidecar. Each distinct target skeleton,
resolved name map, original clip list and sidecar gets a cached result. Binding checks the
map again so changed mesh weights can resolve ambiguous names differently. The first solve
is synchronous and resamples every clip to the target rate. Keep it out of the frame loop.
Drop the set to release the cache or rebuild it for a changed source. Registered rigs retain
their animation data. Register again for a new target asset revision or edited profile.
Automatic asset sync skips the registered revision. A new revision synced without this step
uses the original asset.

### Adopting one clip library

1. Export a source humanoid with the shared clips and their sidecar. Keep target-only clips
   under distinct names. Generate and inspect a profile for each skeleton.

   ```sh
   amper retarget map shared.glb --write-profile shared.bones.json
   amper retarget map tall.glb --write-profile tall.bones.json
   amper retarget map small.glb --write-profile small.bones.json
   ```

2. Ship the three models and their sidecars, the three profiles and one graph. The source
   holds the only copy of the shared clips. Load the models with `Assets::request`. Read
   each profile as bytes through the game’s data loader. Wait for the models to be ready.
3. Create one set with the source. For example, with cached profile bytes and model ids
   in hand, this binds two targets to the same looping graph.

   ```rust
   let source = assets.model(shared_id).ok_or("missing shared model")?;
   let mut set = amper_assets::RetargetSet::new(source, Some(&shared_json))?;
   let graph = anim.single_clip_graph("walk");
   for (id, bytes) in [(tall_id, &tall_json), (small_id, &small_json)] {
       anim.register_retargeted(&assets, id, &mut set, Some(bytes))?;
       anim.validate_graph(id, graph)?;
       let rig = anim.add_rig(id, graph, &Default::default());
       if let Some(error) = anim.binding_error(id, graph) {
           return Err(error.to_owned().into());
       }
       characters.push((id, rig));
   }
   ```

4. Update animation normally and draw each target model with its own rig. Replace
   `single_clip_graph` with `load_graph` for a state machine. Use target-specific
   substitutions for masks and chains. Inspect contacts, foot slide and palm twist on
   every target. The solver writes translation to the hips. A separate stationary bone
   above the hips will have no travel to extract from bone zero.

### Checking two targets

From the repository root, run the playback test with a destination for the contact sheet.

```sh
mkdir -p .scratch
AMPER_RETARGET_SHEET="$PWD/.scratch/humanoid.svg" cargo test --locked -p amper_anim --test retarget
```

Open the SVG. Each column shows one time on both rigs. The first three columns sample
`walk` at source frames 0, 2 and 7 to show both swing phases. The last three sample `reach`
at frames 0, 5 and 9. A has a full chain at 30 Hz. B is 80% as tall, uses 60 Hz, and lacks
shoulders, neck, toes, twist helpers and a middle spine bone. Both have different rest
arm angles and rolls from the source. The clips are short synthetic gestures for checking
the transfer. The in-place walk plants the left foot through frame 4 and the right from
frame 5. Both feet stay down during the reach. The test checks three points on each
planted foot against bind space at every displayed and intervening 30 Hz step (0.1 mm tolerance).

The test steps `Anim::update` and skins a procedural mesh with `PaletteArena::published_joints`.
A CPU projection writes shaded faces. It checks that each left hand moves and that the left
forearm directions agree across targets (dot product above 0.9999). It also runs without
the environment variable, skipping only the file write. This covers the engine palette
and timing. GPU shaders, production skin weights and mocap quality need separate review.

## The canonical humanoid and the profile file

Both rigs are mapped onto one set of canonical bones:

| Bones | Required |
| --- | --- |
| `hips`, `spine`, `head` | yes |
| `spine_mid`, `chest`, `neck` | no |
| `upper_arm_l/r`, `lower_arm_l/r`, `hand_l/r` | yes |
| `shoulder_l/r` | no |
| `upper_leg_l/r`, `lower_leg_l/r`, `foot_l/r` | yes |
| `toes_l/r` | no |
| `thumb_1_l` … `little_3_r` (five fingers, three segments, both sides) | no |

`chest` is the spine bone the arms hang from; `spine` is the first bone above the hips;
`spine_mid` is a bone between them when the rig has one.

Automatic mapping finds the head, hands, feet, toes and fingers by name (it understands
`hand_l`, `hand.L`, `LeftHand`, `mixamorig:LeftHand`, `DEF-hand.L` and the like, and skips IK,
twist, roll and end bones), then places the rest by the hierarchy: the two segments above each
hand are the lower and upper arm, a bone between the upper arm and the spine is the shoulder, the
common parent of the legs is the hips, and the bones between the hips and the head are the spine
chain. Names alone are ambiguous across conventions (`LeftLeg` is a shin in one rig and `leg_l`
a thigh in another), so the hierarchy decides wherever it can. `amper retarget map` prints what it
matched, by name or by chain, what it could not find, and notes on any choice it made.

When two bones match one canonical bone equally well by name (an export with both `DEF-hand.L`
and `ORG-hand.L`, say), the one that carries the model's skin is used and a note names both. A
bone carries the skin when its total skin weight over the mesh is at least one whole vertex's
and the other's is under a tenth of it, so a stray vertex at a sliver of weight decides nothing.
If the model has no skinned mesh, or both or neither carry the skin, and the two sit at the same
depth or have the same name but for a prefix, nothing tells them apart: that is an error until a
profile maps them. Map the canonical bone and the ones the mapping found from it (for a hand: the
lower arm, upper arm and shoulder; for a foot: the lower and upper leg and the toes), since the
mapping walked those from whichever bone it took first. Two bones with exactly the same name
cannot be told apart by a profile, which names bones: rename one in the model. Otherwise the bone
higher in the hierarchy is used, with a note.

Each rig is checked for left and right swapped, as a viewer-side naming or a profile that crosses
the leg chains would have it:

- The arms must be on the same sides as the legs. This needs nothing else and is always an error.
- With +Y up, the direction from the right thigh to the left thigh, crossed with up, is the way
  the names say the rig faces. The toes, or without toes clearly bent knees, must point the same
  way. A knee counts as clearly bent when it sits at least 5% of the leg's length off the line from
  hip to ankle at rest (a bend of about 11°); a slightly bent or overstraightened knee is a few
  millimetres either way and decides nothing. Toes or knees pointing the other way are an error
  naming the bone to fix.
- A rig whose rest pose shows nothing clear (no toes and knees straight or only slightly bent,
  say) cannot be checked, and the report gives one of the notes below. If such a rig also comes
  out facing the other way from the other rig (a facing turn of 180°), the report and its last
  line carry a warning: a mirrored rig looks exactly like that, and its result walks backward with
  its left and right limbs exchanged. Two correct rigs can face opposite ways, so look at a frame
  of the result before trusting it.
- A rig that is really turned half round is not mirrored and retargets normally.

A mirrored rig is fixed by its bone names, or by a profile that maps every left and right bone
the other way round. A rig that is right as named but fails the check (a creature whose knees bend
backward) takes `--target-sides-as-named` (or `--source-sides-as-named`, or `--sides-as-named`
on `retarget map`): the legs' verdict becomes a note. The arms check still applies.

The notes the check can print, in `retarget map` and in the report (prefixed `source` or
`target`):

| Note | What it means | What to do |
| --- | --- | --- |
| `handedness not checked: no toes, and the knees are straight at rest` | No toe bones, and the knees sit under 1% of the leg's length off the line from hip to ankle: nothing shows which way the rig faces. | Nothing, unless the report warns of a 180° facing turn. Then look at a frame: if the result walks backward, the rig's left and right are swapped, so fix its names or map them the other way round in a profile. Once you have looked, the sides-as-named option records it and the warning goes. |
| `handedness not checked: no toes, and the knees sit only N% of the leg's length off straight at rest (it takes 5% to tell a bend)` | The knees bend a little, too little to tell a bent knee from an overstraightened one. | As above. |
| `handedness not checked: the toes and knees point nowhere clear at rest` | The rig has toes, but they sit under the ankle (under 2% of the leg's length forward or back), and the knees are not clearly bent. | As above. |
| `handedness not checked: the toes point sideways at rest` (or `the knees bend sideways`) | The toes, or the knees, point more than 60° away from the way the thigh names say the rig faces: feet splayed wide at rest, or a rig lying on its side. | Check that the rig is +Y up (a head not above the hips gets its own note) and that `map` found the right feet and toes. If both are right, as above. |
| `handedness not checked: the thighs sit one above the other at rest` | Seen from above, the two thighs' heads are at nearly one point, so the names give no direction to face. | Check that `map` found the thighs (`upper_leg_l/r`) and that the rig is +Y up. |
| `handedness not checked: the rig has no thighs mapped` (or `no whole legs mapped`) | Shown only beside the error for missing required bones. | Map the legs. |
| `left and right taken as named (OPTION); the rest pose could not show them: REASON` | The sides-as-named option on a rig the check could not judge. No warning is given for that rig. | Nothing. |
| `left and right taken as named (OPTION), though BONE (upper_leg_l) is on the rig's right side, judged by the way its knees bend` | The check would have refused the rig; the option let it through. | Make sure the rig really is right as named: in a frame of the result, its left arm and leg move as the source's left ones do. |

A profile overrides the automatic mapping one entry at a time:

```json
{
  "bones": {
    "hand_l": "manus_l",
    "lower_arm_l": "forearm_l",
    "toes_l": null
  }
}
```

A name maps that canonical bone to the rig bone; `null` says the rig has none. Canonical bones the
file leaves out keep the automatic mapping. `amper retarget map MODEL --write-profile FILE` writes
the full current mapping as a starting point. It writes it for a rig it refuses too (two bones it
cannot tell apart, left and right swapped, a required bone missing), taking the first candidate
and the names as found, then lists what is unsettled and exits with an error, so there is a file
to edit. A profile is checked: unknown canonical names, a
canonical name given twice, bone names the rig does not have, a name two rig bones share (glTF
allows that; give them different names), one bone used twice, a required bone left unmapped, and
a bone that is not below its canonical parent (say, a lower arm that is not under the upper arm)
are errors. When the profile maps one bone of a chain and leaves the next to the automatic
mapping, the error says so: map the whole chain. A rig missing optional bones retargets normally. Sidecar contacts name bones too: a
contact on a name two bones share, in either rig, is an error.

## What it refuses

Each of these is an error naming what to fix. The ones marked *new* were taken without a word by
the first version of `amper retarget`, which used whichever bone came first or retargeted the rig
as it stood:

- *New:* two bones that match one canonical bone equally well with nothing to tell them apart: a
  model with no skinned mesh, or both or neither carrying the skin. Map the bone and the chain
  found from it in a profile; two bones with exactly one name need renaming in the model.
- *New:* a profile that names a bone two rig bones share. Rename one in the model.
- *New:* a profile with one canonical bone given twice (JSON readers keep the last). Remove one.
- *New:* a sidecar contact on a bone name two bones share, in either rig. Rename one in the model.
- *New:* arms on the other side from the legs, from the names or a profile. Fix the names, or map
  the arms the other way round.
- *New:* legs whose toes, or clearly bent knees, point backward for their names, which retargeted
  as a half turn and walked backward. Fix the names, map the legs the other way round, or for a
  rig that is right as named pass the sides-as-named option.
- Unknown canonical names in a profile, bone names the rig does not have, one bone used for two
  canonical bones, a required bone missing, and a bone that is not below its canonical parent.

`amper retarget map --write-profile` writes the automatic mapping even for a rig it refuses, so
there is a file to start the fix from.

## The maths

For each canonical bone mapped in both rigs, with rotations in model space:

- `Rs`, `Rt`: the rest rotations of the source bone and the target bone.
- `C`: the quarter turn about +Y that turns the source's facing into the target's, from the
  direction between the two hips at rest. Both rigs are taken to be Y-up, as glTF requires.
- `Q`: the rest alignment, the shortest rotation that turns the target bone's rest direction (its
  head to the head of its mapped child) onto the source bone's. This is what lets a T-pose source
  drive an A-pose target. A bone with no child mapped in both rigs (the head, a hand without
  fingers, a foot without toes) takes the alignment of its nearest mapped parent, so it keeps its
  rest relation to that parent. So does a bone whose head and child sit under 1% of the leg
  length apart in either rig, whose direction would be mostly noise; the report names it.
- `Gs(f)`: the source bone's animated rotation at frame `f`.

The target bone's model-space rotation is `Gt(f) = C·Gs(f)·Rs⁻¹·C⁻¹ · Q · Rt`: the source bone's
rotation away from its rest, applied to the target bone's aligned rest. The change is applied in
model space, so neither rig's bone roll (the twist of a bone's own axes) enters it. The local
rotation written to the clip is `Gt(parent)⁻¹·Gt(f)`. Target bones that are not mapped keep their
local rest pose.

The hips also move: `Pt(f) = Pt + g + k·C·(Ps(f) − Ps)`, where `k` is the target's leg length
(thigh plus shin, at rest) over the source's, and `g` is a vertical offset chosen so that the
target, posed in the source's rest shape, has its feet at its own rest height. Without `g`, a
target whose rest knees bend would push its feet into the ground once its legs take the source's
straighter shape. The sidecar is carried across: loop flags, events, strike windows and contact
intervals are kept, contact feet are renamed to the target's bones (a toe contact lands on the
target's foot when it has no toes), `root_travel` is turned by `C` and scaled by `k`, and
`cycle_speed` is scaled by `k`. When the target sidecar's rate differs from the source's, the
clip is resampled with the importer's interpolation and every marker frame is converted, so
markers keep their time in seconds.

## The report

Every retarget prints the mapping of both rigs side by side with the rest turn (`Q`) per bone,
the leg ratio, the facing turn, the hips offset `g` and notes for every bone one rig lacks. Then,
for each clip:

- **Direction in model space.** For bones whose mapped child is the same canonical bone in both
  rigs, the angle between the source's and target's bone direction. The maths makes these equal
  for any mapping, right or wrong, so 0.00° only shows that the solve ran; anything above 0.01°
  is a fault in it. **Whole limbs** compares shoulder to hand, hip to foot and hips to head;
  these differ where the rigs' proportions differ, most at tight elbow and knee folds, and
  through spine bones one rig lacks. Both follow bone heads only, so neither can see a bone
  turned about its own axis.
- **Hand twist.** The angle between the palm's direction in the two rigs: hand to index finger
  crossed with hand to little (or ring) finger. Finger heads sit beside the hand's axis, so this
  is the one measure that sees a hand turned about its own axis: rigs that hold their palms
  differently at rest (the difference is carried into every frame, see Limits), or fingers mapped
  to the wrong bones. It needs the index and the little or ring finger mapped in both rigs, with
  their heads spread across the hand at rest: the palm counts only when it is at least a tenth as
  wide as it is long (the cross product of hand to each finger head, over the farther head's
  distance, against that distance). A rig whose fingers all start at one point gives no palm. The
  report says which hand is not checked and why. Nothing measures twist in the forearm, the legs or the feet:
  foot to toes is part of the bone direction measure, and no bone beside the toes would show a
  foot turned about its own axis.
- **Foot slide.** During each contact interval of the sidecar, how far the contact bone moves
  over the ground, where the ground moves under the model at the clip's root travel per second,
  or for an in-place cycle at its cycle speed against the planted feet's direction. The source's
  slide, scaled by the leg ratio, is printed beside it, so a person can see what the retarget
  added and what the clip brought with it. Slip is the per-frame slide speed as a percentage of
  the ground speed, the unit `amper motion` gates on, measured per clip rather than over the
  motion course. The contact bone is the ankle, so heel-to-toe roll counts as slide in both rigs.
- **Foot height in contact.** How far the target foot's height above its rest height differs
  from the source's, scaled. Foot slide and height follow the ankle only.
- **Not transferred.** Animated source bones whose motion reaches no target bone (fingers,
  cloth or twist helpers the target lacks), and translation on bones other than the hips.

The last line gives the worst value of each measure over all clips, hand twist included (or
"hand twist not checked"), and repeats the warning about unchecked sides when there is one.

## Limits

- **No foot IK.** Rotations are copied, so a target whose thigh and shin are proportioned
  differently from the source's plants its feet a little higher or lower and slides them a
  little more or less. The report measures both. Foot placement at run time can absorb small
  errors; large ones need a clean-up pass this tool does not do.
- **Twist at rest is not aligned.** `Q` is the shortest turn between rest directions. If the two
  rigs hold a limb with a different twist at rest (palms down against palms in), that difference
  carries into the motion.
- **Shoulders.** A target without shoulder bones drops the source's shoulder motion (shrugs);
  the upper arm still points where the source's does. A target with shoulders the source lacks
  keeps them at rest.
- **Missing spine or neck bones** keep orientation right at the bones that exist, but bend the
  chain at different joints.
- **Only the hips translate.** Translation on any other bone, such as a stretchy spine, is
  dropped and reported.
- **Non-uniform or negative rest scale** in a rig makes the model-space rotations approximate; the
  report notes it.
- **Facing** is rounded to a quarter turn about +Y, and a rig whose head is not above its hips
  at rest is reported as possibly not Y-up.
- `amper motion` loads `.glb` units, so it cannot yet run on a packed unit that carries
  retarget clips.
