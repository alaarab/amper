# Preview prefabs and materials

1. Run `amper editor examples/editor/project.json studio.json` from the workspace root.
2. Find **tower.prefab.json** in the bottom dock. Scroll the grid or type in **Filter**. Hover over a tile to read its full path in the filter strip.
3. Click the tower. The scene fits above the dock. Drag the picture to orbit. Scroll through the transform and component fields. A cube stands in for each entity without a **Mesh** path.
4. Drag the upright into the scene twice. Double-click its tile. Click **+** beside **scale Y** and choose **Save**. Both towers change unless you already changed that axis on an instance. Saving updates the prefab base in undo history. You can still undo unrelated scene edits. Save the scene separately to keep new placements.
5. Select **copper.material.json**. Try **Sphere**, **Cube** and **Plane**. Drag the picture to see reflections. Drag past the edge of the plane to inspect its back face. The dock remembers the shape, angle and lights while you browse materials. Switch between **Studio**, **Sunset** and **Rim**. Toggle **Key** and **Fill** separately. Use **Light BG** to check the silhouette on a light background.
6. Choose **PBR**. [Edit the material](material-inspector.md) in the inspector. Choose **Stylized** to compare the base color. **Revert** discards pending edits. **Save** writes the edited parameters. If a save reports an external change, revert, close and reopen the tile.
7. Choose **Low**, **Medium** or **High** for the preview. Low uses the mobile preset. The file dock runs on native builds. WebGL2 omits it.

## Preview a branch

> **Local (experimental in 0.3).** World space is the default. Parent-relative placement has two known gaps. Hot reloading physics bodies during play can leave them out of sync, and 2D transform increments can be incorrect under rotated parents.

1. Attach each moving child with Ctrl-click on **Transform** before saving a branch as a prefab. The file contains a `root` entity and a `children` object. Each child key is a relative path such as `frame/beam`. Older children use world coordinates and keep the original placement offset.
2. Select the prefab. The picture fits the whole branch. Scroll past the root fields to find each child. Choose **Edit prefab** to change scale, translation, rotation and numeric component fields.
3. Choose **Save**. Rotate or scale one placed root. Its attached children follow it. Override a child's local X position, then change Y in the source. The instance keeps X and inherits Y. **Make Local** breaks the prefab link. It leaves the transform mode alone. Save the scene to keep those updates.
4. To rebuild thumbnails, close the editor and remove `.amper-cache/thumbs` under the project. The editor normally reuses thumbnails by file content and checks referenced meshes too.

## Use the dock in a live editor

1. Load the manifest with `EditorProject::load`. Use its parent directory as the project root.
2. Import `AssetBrowser` from `amper_client::editor`. Add `editor.panels.push(Box::new(AssetBrowser::new(root, &project)?))` during native setup.
3. Set `editor.fit_docks = true` to fit smaller windows. Use `editor.viewport_bounds(cx.size)` for the scene camera. Pass the same projection to the editor for picking.
4. Keep the prefab link in each root entity your scene adapter returns. Implement `apply` to update the running scene.

## Capture the first matching asset

1. Run `amper editor examples/editor/project.json studio.json --screenshot prefab prefab.png`.
2. Try `--screenshot prefab-small compact.png` to see editable rows at 900 × 500. Repeat with `--screenshot material material.png`. Use `--screenshot material-small small.png` for a 900 × 500 window. Use `--screenshot plane plane.png` to see the flat surface. The swatch displays the channel values directly. The renderer applies them as linear factors in `base_color`. Optional fields are `shading` (`Pbr` or `Stylized`), `metallic` and `roughness`.
