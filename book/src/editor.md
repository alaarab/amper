# Live scene editor

Run `scripts/with-sccache cargo run -p amper_client --features dev --example editable` from the workspace root. The example opens with the center block selected. F3 hides or opens the editor.

## Move a block and inspect the diff

1. Drag the red X endpoint to the right. Each 25 pixels moves the block a quarter unit. Z undoes the entire drag and Y redoes it.
2. Click **Position X**, type `1.25` and press Enter. Click **Finish / shape** to cycle between a block and an orb. Set **Finish / warmth** to `0.8`. The allowed interval is zero through one.
3. Press S. Run `git diff -- crates/amper_client/examples/assets/editable.json`. Only the edited scalars change. Edit that same file in a text editor and save. A native debug build reloads valid external changes and clears the old gesture and history. A matching editor write leaves the undo stack intact.
4. Click **orb** under Placement, then click the ground. D duplicates the selection one unit along world X. Delete removes it. Press Escape to cancel placement or text entry. Scroll over the panel to reach additional rows.

W, E and R select move, rotate and scale. Drag a colored endpoint along its axis. L switches world and local axes. G toggles snapping of drag deltas to 0.25 units or 15 degrees. The inspector uses XYZ Euler angles in degrees and the file stores a quaternion. World scale projects the requested change onto local scale axes because the document has no shear.

## Reflect a component

Add `amper_edit` to the development build and derive `Edit` for named structs and unit enums. For a renamed dependency or client re-export, use `#[edit(crate_path = amper_client::editor)]` on each derived type. Here is a complete in-memory edit.

```rust
use amper_edit::{Edit, Entity, History, JsonScene, SceneAdapter};

#[derive(Edit)]
enum Finish { Matte, Gloss }

#[derive(Edit)]
struct Paint {
    finish: Finish,
    #[edit(range(0, 1))]
    warmth: f32,
}

fn example() -> std::io::Result<()> {
    let mut scene = JsonScene::new("studio.json".into(), Default::default());
    let mut history = History::default();
    let mut block = Entity::default();
    let paint = Paint { finish: Finish::Matte, warmth: 0.5 };
    block.components.insert("Paint".into(), paint.fields());
    history.set(&mut scene, "block", Some(block))?;
    let original = scene.encode()?;
    let mut moved = scene.read("block").unwrap();
    moved.transform.translation.x = 2.0;
    history.set(&mut scene, "block", Some(moved))?;
    history.undo(&mut scene)?;
    assert_eq!(scene.encode()?, original);
    Ok(())
}
```

New JSON scenes use sorted string IDs, component and field keys, shortest round-tripping decimals, two-space indentation and a final newline. Loaded scenes retain authored whitespace and unchanged numeric tokens on scalar edits. Structural changes use canonical formatting. Keep IDs independent of list positions.

## Connect a live scene

Implement `SceneAdapter` on your data model. Return stable IDs and reflected entity snapshots from `ids` and `read`. Apply replacements, spawns and removals atomically. Include unexposed authoring bytes in `Entity::opaque` so duplication and undo can restore the full object. Leave its id out of that payload. Supply the source path and encoded bytes. The default native save syncs a temporary sibling and replaces the destination on success.

Follow `crates/amper_client/examples/editable.rs` for the client hooks. Enable the client’s `dev` feature, load a font, bind MouseLeft and build a cached `pick_mesh` per static model. Forward `Game::dev_key` to `Editor::key`. Call `Editor::present` before mesh submission with the camera’s projection times view matrix. Use `Editor::selected` to choose a material registered with `with_screen_outline`. Call `Editor::ui` during the UI hook. Return `self.editor.active` from `Game::dev_capture` so the runtime routes sampled actions to the editor and drains gameplay tick edges. Keep forwarding key releases for modifier tracking.

For native debug builds, subscribe with `watch_assets` and `watch_data`. In `Game::reload_data`, parse and validate a temporary scene before installing it and calling `Editor::reloaded`. Editor saves register their exact bytes with the watcher. Other save paths can call `Assets::note_data_write` after a successful write.

## Attach a child

[Local (experimental)](#arrange-a-group) lets a child follow its parent.

1. Give a parent and child paths such as `lamp` and `lamp/arm/bulb`. If `arm` is just a folder, the bulb uses `lamp` as its parent.
2. Select the bulb. Ctrl-click **Transform** to switch from world to local coordinates. The bulb stays in place. The editable fields now show local values. Read the world values below them.
3. Set the local position to (1, 0, 0). Set the lamp at the origin, double its X scale and rotate it 90 degrees around Z. The bulb moves to (0, 2, 0). Moving the lamp during play carries the bulb too.
4. Press Z to undo an edit. Ctrl-click **Transform** again to keep the bulb fixed in world space. Save the scene. Only attached entities store `"local": true`.

Scale multiplies along each axis. Rotation composes as quaternions. The transform stores no shear. Use uniform parent scale for rotated parts that must keep their shape.

## Arrange a group

> **Local (experimental in 0.3).** World space is the default. Parent-relative placement has two known gaps. Hot reloading physics bodies during play can leave them out of sync, and 2D transform increments can be incorrect under rotated parents. See [Attach a child](#attach-a-child) to opt in.

Click the chevron beside **sides** to fold its children. The tree groups stable IDs at slashes, and only local children follow their parent. Click **Filter nodes** and type `left` to reveal matches even in folded branches. Backspace clears characters and Enter returns to shortcuts. Double-click a row’s icon or press F to frame the active object. The example consumes `editor.frame_request.take()` before setting the camera each frame.

Shift-click selects a visible range in the tree and adds an object in the viewport. Ctrl-click toggles in both. Drag from empty space to select projected object origins. The last selected object drives the inspector and local axes. P switches the group pivot between the mean position and the active object. Rotate or scale the pair, then press Z once to undo the whole drag. D duplicates the group with a one-unit offset. Ctrl-C and Ctrl-V transfer resolved entities as JSON through the desktop clipboard, preserving positions and assigning fresh IDs. External clipboard copies are independent snapshots. Within the same editor, tree paste keeps prefab links. See [Organize a scene tree](tree-selection.md). D retains prefab links. Set `Editor::accept` to reject pasted components the host cannot render.

Register each asset with `editor.add_asset(cx.ui, name, entity, &output_dir)` during initialization. Pass the unit output directory from `amper art`. The palette tries `review/draft.png`, `review/turn_00.png`, `gameview/gameview.png` and `review/sheet.png` in order. Missing previews leave the name clickable. Choose an asset and click to place its origin on the nearest mesh or ground plane. G toggles quarter-unit snapping.

## Organize the scene tree

1. In the editable example, select **left** under **sides**. Press Ctrl+N to create an empty **node**. Select **left** again and repeat to get **node_2**.
2. Double-click the **node** label or press F2. Press Ctrl+A to clear the path, type `sides/left/handle` and press Enter. Escape cancels a rename. Double-click the diamond icon or press F to frame the entity.
3. Shift-click **node_2** and drag either selected row onto **center**. The highlighted row becomes their parent. The entities keep their world positions. Drag below the last row to move them to the root. If a name is taken, the tree adds `_2`, then `_3`.
4. Select **left** and press Ctrl+N again. Select **left** and press Delete. Its child disappears with it. Press Z once to restore both.
5. With the pointer over the tree or after clicking a row, use Up and Down to move the selection. Hold Shift to extend it. Left folds a branch or moves to its parent. Right opens a branch or moves to its first child. Enter frames the active entity. In the standalone editor, click the viewport to return the arrows to the camera.
6. Click the eye beside **sides** to hide the branch. Click again to show it. Lock **left** and try to pick it in the viewport. You can still select it in the tree and edit its position in the inspector. Saving leaves the eye and lock settings out of the scene file.

In your own host, check `editor.visible(id)` before submitting each mesh. Set `editor.icon_kind` to a function that takes an ID and an entity and returns `IconKind::Mesh`, `IconKind::Light` or `IconKind::Entity`. The tree supplies folder icons and prefab badges automatically. Bind an action to MouseRight and set `editor.context_action` to its ID to enable the context menu in a custom host.

## Make and edit an instance

With the workspace CLI on PATH, run these commands from the repository root. The first extracts the selected block as a plain entity file alongside the scene. Use a disposable copy of the scene for the remaining commands.

```sh
mkdir -p .scratch
cp crates/amper_client/examples/assets/editable.json .scratch/layout.json
scene=.scratch/layout.json
amper scene list "$scene"
amper scene get "$scene" center > .scratch/block.json
amper scene add "$scene" row/first --prefab block.json
amper scene move "$scene" row/first 2 0 1
amper scene set "$scene" row/first /components/Finish/warmth/value/Number 0.8
amper scene get "$scene" row/first /transform/translation
amper scene remove "$scene" sides/right
```

Get returns resolved JSON. Set takes a JSON Pointer and a JSON value for a translation or scale axis, a complete rotation quaternion, or a reflected scalar (including Choice/selected). Move sets an absolute world position. Add also accepts a complete entity JSON argument or defaults to an empty entity. Each mutation uses the same history validation and save path as the inspector.

Load the copy with `JsonScene::load(".scratch/layout.json")` to inspect the result. The instance stores its prefab path relative to the scene and overrides for X, Z and warmth. Other fields follow the prefab on reload. Ctrl-click a starred row to restore its inherited value. Rotation is one quaternion, so reverting any starred angle restores the whole rotation. Save to drop reverted fields from the file.

## Open a project without running the game

From the engine checkout, open the sample project in its own window.

```sh
scripts/with-sccache cargo run -p amper_tools --bin amper -- editor examples/editor/project.json studio.json
```

The command takes a JSON project file and a scene name relative to a scene root.
Directories resolve from the manifest's parent. The name must match exactly one
file inside the declared roots. Here is the sample manifest.

```json
{
  "scene_roots": ["scenes"],
  "asset_roots": ["."],
  "prefab_dirs": []
}
```

1. Select **block** under **stage** and press F to frame it. The viewport draws each entity as a box with its scene transform. Use the arrow keys to orbit, or hold Shift with the arrows to turn in place. Fly forward and backward with I and K, sideways with J and U, and up and down with O and H.
2. Press W and drag the red handle about 25 pixels along its axis. Press S and inspect `git diff -- examples/editor/scenes/studio.json`. Only the block's translation line changes. Press Z and S to restore the file.
3. Press F2, then Ctrl+A to clear the current path. Type `props/crate` and press Enter. The block now appears as **crate** under **props**. Changing a parent's path also moves its descendants. Paths group entities in the tree, so reparenting preserves world transforms. Structural edits can reformat the document.
4. Shift-click **upright** to add it to the selection. Drag a handle to move both, then press Z once to undo the group move. Ctrl-click toggles an individual selection. Press Escape to cancel an edit.

The command uses `amper_edit::JsonScene`. To use a different file format, load
`amper_tools::editor::EditorProject`, resolve the file with `project.scene(name)?`,
and call `amper_tools::editor::run(project, Box::new(adapter), panels)`
with your loaded adapter and a vector of panels. Implement `SceneAdapter::encode` with your format's
stable writer. For JSON, `amper_edit::patch_json` can preserve unchanged tokens.
Asset and prefab directories are available to project panels. The host takes
boxed implementations of `amper_edit::panels::EditorPanel<PanelCx<'_>>` where
`PanelCx` comes from `amper_client::editor`. Use `cx.editor.history` and
`cx.scene` for undoable changes. Panels reserve left, right or bottom strips
in registration order inside the tree and property columns.

The standalone JSON host uses `JsonScene::load_checked`. Saving refuses to
replace a file changed by another writer. Reopen the scene to pick up those
edits. Panels can read the manifest through `cx.editor.project`. A pointer
press captures that panel through release, including outside its bounds.
Set `*cx.focused = true` to receive keystrokes in `cx.keys` and suspend camera
and editor shortcuts until focus is released.

## Work with branches in the standalone editor

1. Open the studio project above. Select **block** under **stage** and click
   **+** to add a child. Right-click **node**, choose **Rename** and replace
   its path with `stage/block/handle`. Press Enter.
2. Click **Filter nodes** and type `handle`. The tree opens folded branches
   and dims the parents. Press Ctrl+A to clear the field. Try `type:entity`
   or `type:group`. The other icon kinds are `mesh`, `light` and `prefab`.
   Clear the field and press Enter to return to shortcuts.
3. Drag **handle** to the top or bottom edge of **upright**. A line marks the
   drop. Both edges make **handle** a child of **stage**. The top edge inserts before **upright**.
   The bottom edge inserts after it. Drop on the middle of **block** to
   put **handle** back under it. **Make root** moves a branch to the top level.
4. Right-click **block** and choose **Duplicate**. Press Z to undo the whole
   copy. Try **Copy** on **block** and **Paste child** on **upright**. **Copy path**
   puts the ID on the clipboard. The three-dot menu also offers **Delete**,
   **Expand all** and **Collapse all**.
5. Choose **Save branch as prefab** on **block**. This exports
   `block.prefab.json` beside the scene. A number keeps an existing file
   safe. Drag the prefab from the browser into the viewport. The root links
   to the prefab and its children keep their source links. Z undoes placement.
   The exported file stays on disk.
6. Filter with `prefab:` to find instances or `prefab:block type:entity` to
   narrow the results. Click the purple badge to copy the source path.
   In a host that checks `Editor::accept`, hover a warning triangle to see
   why the host rejected an entity. Set `Editor::rejection_reason` to supply
   the message.

## Browse assets and edit two prefab instances

Create a scratch project with one prefab. The example uses a reflected numeric
field so you can see exactly what an override changes.

```sh
mkdir -p .scratch/props/scenes .scratch/props/prefabs
cp examples/editor/scenes/studio.json .scratch/props/scenes/
cat > .scratch/props/project.json <<'JSON'
{"scene_roots":["scenes"],"asset_roots":["."],"prefab_dirs":["prefabs"]}
JSON
cat > .scratch/props/prefabs/lamp.json <<'JSON'
{
  "transform":{"translation":[0,0,0],"rotation":[0,0,0,1],"scale":[0.4,1.5,0.4]},
  "components":{"Light":{"power":{"kind":"u8","range":[0,100],"value":{"Number":30}}}}
}
JSON
scripts/with-sccache cargo run -p amper_tools --bin amper -- editor .scratch/props/project.json studio.json
```

1. In the bottom dock, choose **prefabs**. Click **Filter**, type `lamp` and
   press Enter to place the first match at the center of the visible viewport.
   Drag the lamp tile onto a different spot on the ground to place a second copy.
2. In the right inspector, click **Light / power**, type `60`, and press Enter.
   A star marks the override. Shift-click the first lamp in the scene tree.
   **Light / power** now reads **Mixed**.
3. Enter `80` for both lamps. Press Z once to recover 30 and 60, then Y to
   restore 80 on both. Ctrl-click the starred row to restore each instance's
   inherited value. Press S to save and inspect the two prefab references in
   `.scratch/props/scenes/studio.json`.

Scroll the tree and grid separately. The browser groups GLB and APAK meshes,
PNG and KTX2 textures, materials, prefabs, VFX, audio and scenes. JSON in a
declared prefab or scene directory inherits that kind. Elsewhere use suffixes
such as `.prefab.json`, `.scene.json`, `.mat.json` and `.vfx.json`.
Placing a non-prefab creates an entity with a text field such as `Mesh / path`.
Paths inside the project are relative to the project directory.

Mesh previews use the highest-detail geometry and material base colors.
A prefab with a `Mesh / path` field uses that mesh, otherwise it uses the
standalone viewport's box proxy. Use self-contained mesh files. Texture tiles
decode the source directly. The browser watches the roots for changes and
reuses identical previews from `.amper-cache/thumbs/` under the project.
You can delete that directory to rebuild the cache.

## Edit shared properties in the inspector

Open the standalone studio project above. The same controls work in the
`editable` example.

1. Select **block** and Shift-click **upright**. A dash means the values differ.
   Type a new **Position X** and press Enter. Press Z once to restore both
   positions.
2. Scroll to **Add component** and choose **Appearance**. Rest the pointer on
   **copies** to read its description. Drag that label right by eight pixels
   to add two copies. Hold Shift for smaller changes or Ctrl to snap to a step.
   Press Z once to undo the whole drag.
3. Click the Y value on **offset**, type `2.5` and press Enter. Drag the Y
   label to scrub just that axis. Click **Tint** and enter `#ff8040` or
   `#ff804080` for half opacity. Press Enter to apply it.
4. Click **asset** and enter a GLB or PNG path. If the project has a matching
   file, you can click its tile in the browser while the field is active.
5. Expand **light** to edit **power**. Click **Appearance** to fold it.
   Select just **block** and expand the section again. Click **×** to remove
   the component and Z to restore it.

Register more templates with `editor.register_component("Light", Light::default().fields())`.
Derive `Edit` on nested structs. A nested field keeps a dotted key, so its
JSON Pointer is `/components/Appearance/light.power/value/Number`. Use
`#[edit(color)]` for an RGBA array and `#[edit(asset("glb", "png"))]` for
a path string. Field doc comments supply the hover text.

## Compare a selection in the tree and inspector

1. Open the standalone studio example. Click **block** under **stage**. Press F and find the gold outline in the viewport.
2. Shift-click **upright**. Check that the inspector reports two selected objects. Compare the dash in **Position X** with the shared value in **Position Z**.
3. Enter `1.25` in **Position X**. Press Z once. The dash returns because each object gets its own position back.
4. Ctrl-click **upright** to leave **block** selected. Click the eye on **stage** twice to hide and show the branch. The eye changes only your view.

## Filter, reset and reuse inspector values

1. Open the standalone studio project. Select **block**, then **upright**.
   Use the back arrow beside the entity icon to inspect **block** again.
   The forward arrow returns to **upright**. Go back to **block**.
2. Choose **Add component**, then **Appearance**. Click **Filter properties**,
   type `power` and press Enter. The inspector shows matching fields even
   inside folded groups. Drag across the filled bar to set **Power**.
   Click its curved arrow to restore the registered value. Press Z to undo
   the reset. Clear the filter with **×**.
3. Click the upper arrow on **Copies** to add one. Right-click **Copies** and
   choose **Copy value**. Change the number, right-click it again and choose
   **Paste value**. Use **Copy property path** to get
   `/components/Appearance/copies/value/Int/value` for `amper scene set`.
4. Click the **Tint** bar. Pick a hue on the vertical strip, then drag in
   the square to change saturation and brightness. Drag across the checkerboard
   to set opacity or type `#ff804080`. Click **Done** to keep the color.
   Open the picker again to reuse a recent color. Escape cancels the preview.
   Press Z once to undo the entire color edit.
5. Click **…** beside **Asset** and choose a matching tile in the asset dock.
   You can also click the path and type a replacement. The standalone sample
   accepts GLB and PNG files.

A star marks a prefab override. The arrow restores the inherited value on
an instance and the registered component value on an ordinary entity.
A transform arrow resets all three axes of that row. Ctrl-click a starred
position or scale axis to reset just that axis.

Use `#[edit(unit = "m")]` on a number or vector to display a suffix.
Enter the number alone. In a custom host, bind a button action to `MouseRight` and store it in
`Editor::context_action` to enable the tree and inspector row menus.

See `docs/roadmap-0.3.md` in the repository for the next editor changes under consideration.
