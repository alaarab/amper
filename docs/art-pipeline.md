# Art pipeline

`amper art` takes a model from a Blender script to a `.zpak` the engine loads, with a check,
a review sheet and a packet for an outside critic on the way. It runs Blender headless
for the steps that need it and the engine's own packer and renderer for the rest. It never
calls a language model.

A unit is a folder with two files:

```text
units/beetle/
  build.py      builds the model and its clips in an empty Blender scene
  art.json      name, budgets, clips, export and pack options, references, style notes
  reference.png (any reference images art.json names)
```

`tests/art/bobbin/` is a small working example: a beetle-like creature with one looping clip.

## Rebuild on save

Run `amper art watch units/beetle` and leave it running. Each pass runs build,
export, check and pack with `--changed`. Point a native debug client with the `dev` feature at
`cx.watch_assets("units/beetle/out/pack")?` and request the resulting
`beetle.zpak` from that folder. Use `--out` or `--profile` to choose another output
tree. Watch its `pack` subfolder.

The watcher samples source paths, sizes and modification times every 250 ms. It waits
for two matching samples before rebuilding. It follows unit files, build inputs,
Python paths, resolved kits, profiles, export scripts and source textures. Marked output trees, hidden
directory entries and Python caches are skipped. Saves during a build queue a
follow-up pass. One watcher owns the unit at a time and each Blender run uses the
usual `AMPER_ART_SLOTS` pool. Watch waits for a command writing to the same
output folder to finish. A one-shot command reports an error if the folder is busy.

Each attempt prints one timed line. A failed step leaves the last pack in place.
Fix the source and save again. Stop with Ctrl-C. Run `amper art all` separately
when you need review sheets, critique or renderer captures.

## Running it

```sh
amper art status                           # slots, current load and limit
amper art doctor units/beetle              # check the setup
amper art all units/beetle                 # every step, in order
amper art review units/beetle --profile blue.json --draft --json
amper art all units/beetle --out /tmp/beetle
```

Use the same profile for each step. Output goes to `<unit>/out/` by default or
`<unit>/out-blue/` with `--profile blue.json`. The draft above lands in
`out-blue/review/draft.png`. An explicit `--out` takes precedence. Each step reads what the
step before it wrote and says which step to run first when that output is missing.

The steps replace and delete files in that folder (`critique` empties its own), so the tool
writes only into a folder it made: one holding a `.amper-art-out` file. A missing or empty
folder is created or used and gets that file. Any other folder is refused untouched, with an
error saying so: give `--out` a new or empty folder, or leave it off. A `<unit>/out` from
before the marker existed has to be deleted once.

### Checking setup

Run `amper art doctor UNIT` before the first build. It reads `art.json`, checks the build
script, any export script, each Python import folder and each reference image, resolves kit names and pinned versions,
reports slot availability, locates Blender, checks the output folder and reports whether this binary includes `golden`.
It prints one line per check and exits 1 if any check fails, including a missing `golden`
feature. It never launches Blender or creates the output folder. Use `--out DIR` to check
a different destination. Pass `--profile FILE` to validate the overrides and check the corresponding output folder.

## Pipeline order

| Step | Needs | Writes |
| --- | --- | --- |
| `build` | Blender | `out/<name>.blend`, `out/.work/build.json`, `out/provenance.json` |
| `export` | Blender | `out/export/<name>.glb`, `<name>.anim.json`, `report.json` |
| `check` | | `out/check.json`; fails on any problem |
| `review` | Blender | `out/review/sheet.png` or `out/review/draft.png` |
| `critique` | | `out/critique/` |
| `pack` | | `out/pack/<name>.zpak` |
| `gameview` | the `golden` feature | `out/gameview/gameview.png` |
| `portrait` | the `golden` feature and a pack | `out/portrait/<name>.png`, `sheet.png`, `portraits.json` |

### Quick reviews

Run `amper art review UNIT --draft` to write `OUT/review/draft.png`. Each draft uses
Workbench, four views, two poses per clip, 192 pixel tiles and one sample. These settings
override `review` for this step only. Draft frames go in `review/draft-frames`.
The final `review/sheet.png` stays intact.

Use `amper art all UNIT --draft` to skip critique and keep the other steps. To prepare a
critique after changes, run `review` again without `--draft`. Critique always reads the
final sheet, even when there is a newer draft.

### Reading results from a script

Append `--json` to any step, including `doctor` and `all`. Human output goes to stderr.
Read one JSON object from stdout even when the command fails. The exit code stays the same.

| Field | Meaning |
| --- | --- |
| `name` | Unit name, or null if unavailable. |
| `profile` | Profile file stem or null. |
| `provenance` | Build record with input hashes and kit names, versions and SHA-256 hashes. Later steps read the saved record. Doctor snapshots current inputs. Null if unavailable. |
| `steps` | Entries in execution order. The command stops at the first failure. Errors before any step leave this list empty. |
| `steps[].step` | Step name, such as `check`. |
| `steps[].status` | `ok`, `failed` or `skipped`. Drafts skip critique. Engine renders require `golden`. Empty portraits count as skipped. |
| `steps[].elapsed_ms` | Wall time in milliseconds, including waits. |
| `steps[].wait_ms` | Milliseconds spent waiting for machine load or the Blender lock. |
| `measured` | Measurements from this check, or null if unavailable. Compare `triangles` with both level-0 limits, `joints` with `bones`, and the other values with the same names in `budgets`. The LOD list starts at level 1 and uses null for gaps. |
| `budgets` | Required limits and any optional limits from the unit, or null if unavailable. |
| `problems` | Strings from this check. An empty list can also mean check never ran. |
| `artifacts` | Absolute paths by kind for this run. Keys include `blend`, `glb`, `sidecar`, `report`, `check`, `sheet`, `draft`, `critique` (packet folder), `zpak` `gameview`, `provenance`, `portrait:<name>`, `portrait_sheet` and `portraits` (manifest). |
| `error` | Failure message, or null on success. |

## Environment variables

| Variable | Use |
| --- | --- |
| `AMPER_BLENDER` | Blender executable. Falls back to PATH and standard installation folders. |
| `AMPER_ART_KIT_ROOTS` | Kit search folders separated by `:` on Linux and WSL or `;` on Windows. |
| `AMPER_ART_CONTEXT` | Set by the tool for the build script to read its context file. |
| `AMPER_ART_PYTHON` | Folder of replacement Blender scripts for development. |
| `AMPER_ART_SLOTS` | Concurrent Blender processes, 1–16. Defaults to CPU threads divided by eight, rounded down and clamped to 1–4. |
| `AMPER_ART_MAX_LOAD` | Positive one-minute load limit on Linux and WSL. Defaults to 1.5 times the CPU thread count. |
| `AMPER_ART_MAX_WAIT` | Seconds allowed for each wait. Defaults to 1800. |
| `AMPER_ART_LOCK` | Override the base slot lock path for testing. |

On WSL, Windows installs under mounted drives work through `wslpath`. The tool retries
a failed WSL launch up to five times. Blender runs at low priority where possible.
The bundled scripts in `crates/amper_tools/src/art/blender/` are written to
`out/.work/blender/` on each run. An override logs the script location to stderr.

Give workers separate output folders and the same slot settings. Each launch waits
for load to drop below the limit, then takes the first free slot. Each wait reports
progress once a minute. Blender itself has no time limit. Run `amper art status` to
see load, limit and slot holders without a unit or Blender. Slot files start at
`/tmp/amper-art-blender.lock` (the temp folder on Windows) and add `.2`, `.3` and so on.
If shared locks are inaccessible, the tool warns and uses independent per-user locks.

## Adding a unit

1. Make the folder and write `build.py`. It runs in an empty scene (factory settings, no
   startup file). Its arguments arrive after `--`: `--out OUT` first, then `build.args`.
   Build the model in metres, Z up, standing on Z = 0, facing -Y. Make one armature, bind the
   meshes to it with an Armature modifier, and make one action per clip, named as the clip unless it sets `action`.
   Sockets are empties named `socket_*` parented to a bone, so a unit with sockets needs a
   skeleton. The tool saves the scene when the script ends; the script does not need to.
2. Write `art.json` (below). Start the budgets from a similar unit.
3. Run `amper art all <unit>`. Read the check output, look at `out/review/sheet.png`, and
   change the script until both are right.
4. Run the critic loop (below) until the critic passes it.
5. Copy `out/pack/<name>.zpak` (or the export, if the game packs at build time) into the
   game's assets.

## art.json

Unknown fields are errors. Every problem in the file is listed at once, with its field.

```json
{
  "name": "beetle",
  "build": {"script": "build.py", "args": ["--draft"], "python_path": ["../../kit"]},
  "budgets": {"triangles": 1500, "bones": 8, "texture_bytes": 65536, "packed_bytes": 200000},
  "clips": [
    {"name": "idle", "loop": true},
    {"name": "attack", "loop": false, "events": [{"name": "impact", "frame": 10}],
     "strike": [8, 12]},
    {"name": "walk", "loop": true, "cycle_speed": 1.5}
  ],
  "skeleton": {"required_bones": ["root", "head"], "sockets": ["socket_head"],
               "feet": ["foot_l", "foot_r"], "toes": ["toe_l", "toe_r"]},
  "export": {"texture": "{out}/beetle.png"},
  "pack": {"max_texture_size": 1024, "color_encoding": "bc7"},
  "references": ["reference.png"],
  "style": "Round, friendly, flat colours.",
  "review": {"turntable": 8, "poses": 5, "tile": 320, "engine": "eevee", "samples": 16},
  "fps": 30
}
```

Frames are zero-based and counted from the start of the clip's action, at `fps`. An event or
strike frame past the clip's last frame is written to the sidecar, and then `check` and `pack`
fail when they read it (`invalid animation markers for <clip>`). In
`build.args`, `export.args` and `export.texture`, the tokens `{out}`, `{export}` and `{unit}`
become the output, export and unit folders (absolute) and `{name}` the unit's name.

| Field | Meaning |
| --- | --- |
| `name` | Required. Lowercase letters, digits, `_` and `-`. Names the output files. |
| `build.script` | The build script, relative to the unit folder. Default `build.py`. |
| `build.args` | Passed to the script after `--out OUT`. Tokens are replaced. |
| `build.kits` | Shared kits in import order. Each entry needs a name and may pin a version. |
| `build.inputs` | Extra source files and folders to hash, relative to the unit. |
| `palette` | Object of named JSON values for the build script. |
| `build.python_path` | Extra import folders for the script, relative to the unit folder. |
| `budgets` | The first four fields below are required, each above 0 except `bones`. |
| `budgets.triangles` | Triangles over every level-0 mesh. |
| `budgets.bones` | Joints in the skin. 0 for a static model, which then has no clips and no `skeleton` fields. |
| `budgets.texture_bytes` | GPU texture bytes after packing: every mip of every texture. |
| `budgets.packed_bytes` | Size of the `.zpak`. |
| `budgets.min_triangles` | Optional minimum over level-0 meshes. |
| `budgets.lod_triangles` | Optional triangle ceilings for levels 1, 2 and so on. Each listed level must exist. Extra levels are unrestricted. |
| `budgets.texture_edge` | Optional maximum packed width or height in pixels across all textures. |
| `budgets.clip_seconds` | Optional maximum total duration of all exported clips in seconds. |
| `clips` | Every clip the export must have, in the order the review shows them. Empty for a static model. |
| `clips[].name` | Required. Exported clip name. Free text, unique; output file names never use it. |
| `clips[].action` | Blender action for export and review. Defaults to the clip name. |
| `clips[].loop` | Required. Whether the clip loops; check compares it with the export. |
| `clips[].events` | `{"name", "frame"}` markers added to the action's pose markers in the sidecar. `frame` is a frame number within the clip, from 0 to its frame count. |
| `clips[].strike` | `[start, end]` frames within the clip, `0 <= start <= end <=` its frame count: the window in which an attack connects. Written to the sidecar. |
| `clips[].cycle_speed` | Metres a second the unit moves over the ground at normal playback, 0 or more, for matching playback to movement. Without it the engine measures it from the feet's contacts. |
| `skeleton.required_bones` | Bone names the skin must have. |
| `skeleton.sockets` | Socket names, each starting `socket_`, that must exist. Needs a skeleton. |
| `skeleton.feet` | `[left, right]` ankle bones, each the child of a knee and hip, for the engine's foot planting. Default `foot_l`, `foot_r`. |
| `skeleton.toes` | `[left, right]` toe bones for foot planting; a foot whose toe is missing uses its ankle. Default `ball_l`, `ball_r`. |
| `export.script` | A unit's own export script, run in Blender instead of the shared one. It must write `{export}/<name>.glb` and, with clips, `<name>.anim.json`. |
| `export.args` | Arguments for that script. Tokens are replaced. |
| `export.armature` | The armature that build, export and review use when the scene has more than one. |
| `export.texture` | With the shared exporter, a PNG that replaces every material with one material embedding it. Tokens are replaced; a relative path is relative to the unit folder. |
| `export.material_extras` | glTF extras written on that one material. |
| `pack.max_texture_size` | `amper pack --max-texture-size`, above 0. Default 1024. |
| `pack.color_encoding` | `bc7` (default), `legacy`, `rgba8`, or for phones `astc` and `astc4x4`. |
| `references` | Images the model should match, relative to the unit folder. Any format Blender reads, at most 16384 pixels on a side. |
| `style` | Free-text style notes for the critic. |
| `portraits` | Optional list of portraits, in sheet order. An empty list skips the step. |
| `portraits[].name` | Required file stem. Use ASCII letters, digits, underscores and hyphens. Names must be unique ignoring case. The sheet reserves `sheet`. |
| `portraits[].size` | Required `[width, height]` in pixels, each 16–1024. |
| `portraits[].clip`, `seconds` | Pose at a nonnegative time in seconds. Defaults to the first clip at 0, or the rest pose without clips. Clips repeat as in gameview. |
| `portraits[].yaw`, `pitch` | Camera angles in degrees. Defaults are 30 and 10. Zero looks from +Z, positive yaw turns toward +X and positive pitch raises the camera. |
| `portraits[].frame` | `full` fits the entire posed unit, `bust` (default) fits the top 45% of its height and `head` fits the top 22%. |
| `portraits[].bone`, `radius` | Supply both to override `frame`. The camera centres on the posed bone and fits the positive radius in metres along the shorter side. |
| `portraits[].margin` | Fraction of each side to leave around the subject, from 0 to less than 0.5. Default 0.08. |
| `portraits[].background` | `"transparent"` (default) or `[r, g, b]` with integer channels from 0 to 255. |
| `review.turntable` | Turntable views, 1-36. Default 8. |
| `review.poses` | Frames shown per clip, 1-12. Default 5. |
| `review.tile` | Tile size in pixels, 64-1024. Default 320. A sheet over 64 million pixels is refused before anything renders: lower `review.tile`, `review.poses` or `review.turntable`, or list fewer clips or references. |
| `review.engine` | `eevee` (default), `workbench` or `cycles`. |
| `review.samples` | Render samples, 1-1024. Default 16. |
| `fps` | Scene frame rate, 1-240. Default 30. |

### Shared kits and profiles

Set `AMPER_ART_KIT_ROOTS` to the absolute path of `tests/art/kits` and add this
build configuration to a unit.

```json
{
  "build": {
    "kits": [{"name": "paint", "version": "1"}],
    "inputs": ["patterns", "colours.json"]
  }
}
```

Exactly one root must contain a `paint/` folder. Its `kit.json` looks like this.

```json
{"name":"paint","version":"1","python_path":["python"]}
```

The manifest name must match the folder. Its version must match any version pinned by
the unit. Import folders are relative to the kit and default to `["."]`. Python searches
the script folder first, then `build.python_path`, then each kit's folders in list order.

Pass the same `--profile FILE` to each step, or run `amper art all <unit> --profile blue.json`.
For example, this profile exports the Blender action `idle` under the name `rest`.

```json
{
  "budgets": {"triangles": 1800},
  "clips": [{"name": "rest", "action": "idle", "loop": true}],
  "palette": {"shell": [0, 0, 1]}
}
```

Objects merge recursively by key. Lists and other values replace the original value.
A profile can set `budgets`, `clips`, `skeleton`, `pack`, `export`, `review`, `style`,
`references`, `portraits`, `fps` and `palette`. The unit owns `name` and `build`. Paths stay relative
to the unit. The file stem must use ASCII letters, digits, underscores or hyphens.
Here the default output is `out-blue/`. Even with `--out`, the marker refuses a
different profile or a run without one.

The build script can read `OUT/.work/context.json` through its environment.

```python
import json
import os

with open(os.environ["AMPER_ART_CONTEXT"], encoding="utf-8") as source:
    context = json.load(source)
shell = context["palette"].get("shell", [1, 0, 0])
```

The file contains `unit`, `profile` (null without a profile), `palette`, `clips` with
resolved actions and `kits` with each name, version and folder as Blender sees it.

A successful build writes `OUT/provenance.json` with the tool version, the profile
file's SHA-256 (null without a profile), each kit's name, version and SHA-256, and
a SHA-256 for `art.json`, the build script and `build.inputs` together. The tool hashes
sorted relative paths and file contents, skipping Python caches and hidden kit folders.
Explicit kit import folders are included even when hidden or outside the kit.
List local helper modules and source assets in `build.inputs` to include them.
`check` reports a problem if a kit version differs from the build record.

## Inspecting the outputs

**build** runs `build.py` in headless Blender, saves the scene as `out/<name>.blend`, and
records the scene's meshes, triangles, bones and actions.

**export** writes binary glTF from the saved scene: metres, +Y up, the unit's front along +Z.
The unit is the armature and the meshes it deforms or parents; without an armature, every
mesh that renders. Each clip is exported from its configured action; an action not
listed in `art.json` is left out. The sidecar gets each clip's frame count and loop flag, the
action's pose markers and the configured events. Exporting after removing the last clip
clears the previous sidecar. A game with its own exporter (baking,
decimation, level-of-detail meshes) keeps it by naming it in `export.script`.

**check** validates the glb with `gltf_validator` (as `amper pack --check` does), packs it in
memory with the unit's pack options, and reads the pack back. It fails when:

- triangles, joints, packed texture bytes or the packed size are over budget;
- level-0 triangles fall below the minimum, a required LOD is absent or over budget,
  or texture edges or total clip duration exceed their limits;
- a clip in `art.json` is missing from the glb or the sidecar, or its loop flag differs;
- the glb has a clip that `art.json` does not list;
- a required bone or socket is missing, or two bones share a name;
- the glb fails the validator or cannot be read (`check.json` then holds `"passed": false`
  and the error; a failed run never leaves an earlier pass behind);
- a skinned mesh has vertices with no joint weight;
- the pack does not read back as the model it was made from.

Each problem is one line with the numbers, for example
`triangles: 1620 is over the budget of 1500 (level-0 meshes)` or
`clip walk: missing from the exported file (it has: idle, attack)`.

**review** renders the saved scene in Blender: a turntable at a slight elevation starting
from the front, then a row per clip at evenly spread key frames from a three-quarter view
(a loop leaves out its last frame, which repeats the first; a one-shot keeps it). The
references are placed down the left of the sheet.

**critique** writes `out/critique/`: the sheet, the references, `prompt.md` and
`packet.json`. Nothing about how the model is built goes in.

**pack** packs the export with the engine's packer and the unit's pack options, and fails
over `packed_bytes`.

**gameview** loads the `.zpak` into the engine and draws it with the engine's renderer and
animation runtime, headless (Lavapipe by default; `--backend gl` or `any`): four turntable
sides, then each clip at the review's key frames, posed by the engine. It needs `amper` built
with `--features golden`; without it the step says so and is skipped. It uses the engine's
default material and lighting with packed emission, so a game whose models use their own material module sees
the texture here as the default shading shows it.

**portrait** renders icons and cards with the same engine renderer.

Add entries like these to `art.json` and run `amper art portrait units/beetle` after `pack`.
You can adjust the framing and rerun the step without starting Blender.

```json
{
  "portraits": [
    {"name": "icon", "size": [48, 48], "frame": "full"},
    {"name": "card", "size": [240, 320], "clip": "idle", "seconds": 0.25,
     "bone": "body", "radius": 0.3, "background": [48, 52, 60]}
  ]
}
```

The engine fits the camera to the skinned mesh and downsamples the render for smooth
edges. Check the labelled grey sheet for framing. Each item in the `portraits.json` array
gives the `name`, pixel `size` and PNG `file` relative to that folder.
With entries, `all` runs this step after `gameview`. A build without `golden` reports
that it skipped the render. Without entries, both commands skip it silently.

## The critic loop

The tool does not judge the art. `critique` prepares a packet for a separate reviewer, a
person or a model given only the packet. `prompt.md` asks for a 1-10 score with evidence for
likeness to the references, style, colour, readability, motion and defects, at most five
fixes a modeller can act on, and a JSON answer. It passes only when every score is 7 or more.

1. Run `amper art all <unit>`.
2. Give `out/critique/` to the critic, with nothing else.
3. Apply the fixes in `build.py`, and rerun from `build`.
4. Repeat until the critic passes the unit and `check` is clean.

Keep the critic separate from whoever edits `build.py`, so it judges the pictures and not the
intent.

## Maintaining the sample

CI has no Blender, so it never runs the Python. The tests that need no Blender run on the
sample's checked-in export, `tests/art/bobbin/export/`; the Blender test, run where Blender
exists, fails when a fresh export of the sample measures differently from it. After changing
the scripts or the sample, regenerate it:

```sh
amper art build tests/art/bobbin --out /tmp/bobbin
amper art export tests/art/bobbin --out /tmp/bobbin
cp /tmp/bobbin/export/bobbin.glb /tmp/bobbin/export/bobbin.anim.json tests/art/bobbin/export/
```

### Triangle targets

Set `"export": {"lods":[4500,2200,1100]}` for three decreasing triangle ceilings
across all parts. Each level starts from the source in bind space. Collapse favours
marked UV seams and reserves up to eight triangles per part. Inspect silhouettes
and deformation at the intended distance. The importer reads the `_LOD0` suffix
and subsequent levels. `budgets.triangles` covers level zero and
`budgets.lod_triangles` starts at level one. Omit `lods` to keep the original meshes.

### Baking an atlas

The shared exporter can unwrap the highest exported level, bake its materials with
Cycles and reuse that atlas on all lower levels. For example, use this `export`
object in place of `texture` or a custom script.

```json
{
  "export": {
    "lods": [3000, 1500],
    "bake": {
      "size": 512,
      "team_material": "Cloth",
      "team_channel": "alpha",
      "preview_tint": [0.15, 0.35, 1.0]
    }
  }
}
```

Use Principled, Diffuse, Emission or Mix Shader nodes. Colour and strength
inputs can include procedural nodes. The result is one opaque material with an
sRGB base texture and an emissive texture (the built-in emissive shader's RGB mask).
The two square images count towards texture budgets. Size is in pixels, 32 to 4096.
Lighting, normal maps, transparency and other surface shaders are outside this bake.

Omit both team fields for fixed colours. For team colours, choose a material
with `team_material` or a weighted vertex group with `team_group`. The bake
neutralizes the covered base and glow to luminance. By default it writes
coverage into base-colour alpha (byte 128 for none, 255 for full) and appends
`#team_alpha` to the opaque material name. Keep this suffix when renaming
materials. It distinguishes the mask from an ordinary opaque texture.
Re-export and repack older bakes to add the marker.

Set `Look { color: [0.15, 0.35, 1.0], ..Look::default() }` per instance.
The stock shader multiplies covered pixels by this linear RGB tint. White
keeps the neutral bake. The optional `preview_tint` sends the same colour to
gameview and portrait renders without changing the pack.

For glow, call `RenderSetup::set_emissive_material(id)`. This also supports
`team_channel: "mask_alpha"`, which puts coverage in emissive alpha and
appends `#team_mask_alpha`. Use the default `"alpha"` channel if the model
also draws without emission.

### Lost shader colour

A procedural shader mix can export black base factors and identical flat white
emission instead of the painted colours. Check and gameview name the affected
level-zero materials when this fallback repeats, or when all base factors are
black with no emission. Use `export.bake` or connect a base texture directly.
This is a material check. It cannot detect every lighting, UV or camera problem.

### Incremental runs

Run `amper art all UNIT --changed` once to record each successful step in
`OUT/.work/`. Repeat the command after edits. Individual steps also accept
`--changed`. The CLI reports unchanged steps as skipped. A normal invocation
still runs the requested steps.

Each record includes the tool version, embedded Blender scripts, effective
settings for the step, and SHA-256 hashes of input and output files using the
provenance hash format. The build key includes kit content, Python paths,
the script and declared inputs. List other files read by the build script or a
custom exporter in `build.inputs`. Both steps hash those paths. A shared export
texture under the output folder counts as a build output. Build, review and
shared export also hash the replacement scripts in `AMPER_ART_PYTHON`.
CI checks do not reuse local check receipts. Run without the flag after changing
external software or environment settings. The build provenance describes the
last actual build.

Editing style alone refreshes the critic packet. Changing triangle budgets reruns
check. Check and pack also track the GLB's external buffers, material images
and adjacent animation sidecar. Draft and final reviews have separate records. A missing or modified
output runs its producer again. Check saves the bytes that passed the round trip
and budgets to `.work/checked.zpak`. Pack verifies the check record and its files
before reusing those bytes. Deleting the published pack therefore needs no new
compression while the checked copy is intact.
