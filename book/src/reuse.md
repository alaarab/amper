# Reuse a branch

1. Select a root in the scene tree. Open its menu and choose **Export and link prefab**. The editor writes a new file beside the scene.
2. Change a property. An asterisk marks a local change. Ctrl-click it to revert. To publish just that change, select one instance and Ctrl+Shift-click the changed property. This writes the immediate prefab to disk. The current scene refreshes linked instances. Use Undo to restore the file and the previous overrides. If another writer changed the file, Undo stops without overwriting it.
3. Choose **Editable Children** on the instance to edit a linked descendant. Rename the instance in your scene. Its link still points to the original child in the source file.
4. Export the linked root again to make a variant. Repeat to build another level. Publish a value in the first file. Switch to a parked scene to refresh its linked instances, including variants. Each level inherits values it has left alone. Use **Make local** to cut a link.
5. For a minimal variant, save this as a prefab beside the original. It doubles the X scale if the original scale was one. The other axes and children follow the source.

   ```json
   {
     "prefab": "lamp.prefab.json",
     "overrides": { "scale": { "0": 2.0 } }
   }
   ```

## Share a resource or copy settings

1. Assign the same asset path to two fields. Both use the same file. Use the resource row to make a local copy before editing just one. Undo restores the link.
2. Ctrl+Shift-click a component heading to copy its settings. Select the target instances and Ctrl-click the same heading. Undo restores the entire selection. The editor keeps one preset per component for this session.
3. In tools, use `ComponentPreset::capture` and serialize the result with Serde to keep a preset between sessions. Apply it with `ComponentPreset::apply`.

## Use a package

1. Put `plugin.json` in a package folder. Use the API 1 plugin format. For example, save this in `../kit/plugin.json` relative to the project folder.

   ```json
   {"name":"kit","version":"1.2.0","engine":">=0.2, <0.4","api":1,"extensions":{}}
   ```

2. Put shared files under `assets/` and prefabs under `prefabs/`. Add `packages.json` beside `project.json`.

   ```json
   {"kit":{"path":"../kit","version":"^1.2"}}
   ```

3. Open the project. The editor adds those two folders to its search paths. Use `=1.2.0` for an exact version.
4. To use Git, replace `"path":"../kit"` with `"git":"file:///absolute/path/to/kit","rev":"FULL_COMMIT"`. Substitute a 40-digit commit from `git rev-parse HEAD`. HTTPS URLs work too.
5. Review the dependency list. From the engine checkout run `cargo run -p amper_edit --example install_packages -- /absolute/path/to/project.json`. Ignore `.amper-packages/` in version control. Opening the project uses the installed copy offline. Update the revision and rerun the command to upgrade.
6. For a Rust package, add its printed folder as a Cargo path dependency in your game. For a native plugin, review the library before installing and enabling it in the plugin host. Tools can get the paths from `amper_edit::packages::resolve` through `cargo_manifest` and `library`. Resolution alone never runs package code.

## Check a nested edit

1. Export a lamp with a bulb. Export the linked lamp as a desk lamp. Export the desk lamp again as a reading lamp.
2. Enable Editable Children on the reading lamp. Change the bulb's power and tint. Ctrl+Shift-click the power value. Open the reading lamp file and find the power change. The tint stays in the scene. Ctrl-click tint to inherit it again.
3. Change the first lamp's bulb scale. Reopen the scene and check that all three lamps picked up the scale. The reading lamp keeps its power setting.
4. Keep the source files in version control. If you remove a field or child that still has overrides, restore the source or change the affected key under `overrides.values` or `child` in the scene. Match the new field type. Break inheritance cycles by restoring one link to a plain entity. Keep chains below 32 files.
5. If an installed package changes on disk, move its cache folder aside and rerun the installer. Use different asset paths for different packages.

A placed root carries its children with it. Moving the root ten units adds ten to the inherited position. Apply on a child writes the position relative to that placement. Before deleting a source child, detach any renamed copies you want to keep. Check the paths of new descendants after renaming a subtree.

Git installs use `.amper-packages/<revision>/<name>/`. The final folder keeps the plugin name. Use that folder when installing the plugin.
