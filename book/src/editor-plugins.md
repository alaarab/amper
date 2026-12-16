# Extend the editor

## Try two plugins

1. Build the desktop editor with `cargo build -p amper_tools --bin amper`. Put its output folder on your PATH.
2. From the checkout, run the commands below. Each install copies a folder into the project's `addons/` directory. New packages start disabled.

   ```sh
   amper plugin install examples/editor crates/amper_plugin/samples/selection
   amper plugin install examples/editor crates/amper_plugin/samples/diamond
   amper editor examples/editor/project.json studio.json
   ```

3. Open **Project Settings / Plugins** at the bottom. Click a package name to switch it on. Reopen the list to switch on the other package. The editor saves enabled names in `plugins.json` beside `project.json`. For automation use `amper plugin enable examples/editor selection` or replace `enable` with `disable` before opening the project.
4. Select the block. Find its path in **Selection** and the green diamond above it. Click **Raise** or press F10 with the script editor closed. Undo and redo the move with the editor shortcuts. Add **Beacon** from the component picker to see a light icon in the tree.
5. Select a light. Click **+** beside the power label to add 0.25 to the selected lights in one history entry. Click **−** to subtract. The value remains editable.
6. Edit a line in `addons/diamond/plugin.json`. Choose **Reload plugins**. If a load fails, open the list to read the error. Disable a package to remove its controls. Existing scene data and undo entries survive.

## Draft asset library package v1

1. Make a folder with the package name. Use ASCII letters, digits, underscores and hyphens. Include a license and a UTF-8 `plugin.json` at its root. Keep the manifest under 1 MiB. This example adds a bottom panel.

   ```json
   {
     "name": "watch",
     "version": "1.0.0",
     "engine": ">=0.2, <0.4",
     "api": 1,
     "extensions": {
       "docks": [
         {"side": "Bottom", "title": "Watch", "text": "{selected}"}
       ]
     }
   }
   ```

2. Use a semantic package version and a Cargo-style engine version requirement. The loader checks the workspace package version and API 1 separately. The samples cover 0.2 and 0.3 while the release branch moves to 0.3. Provide exactly one of `extensions` or `library`. See the sample manifests and the Rust types in `amper_plugin` for the schema.
3. Set a dock's side to `Left`, `Right` or `Bottom`. Use up to four docks. The text can include `{selected}`. Add `"buttons":["Raise"]` to call a tool by label. Use up to four buttons. Click a dock title to cycle between installed docks. Choose **Next page** for more tools or plugins. Gizmos use pairs of local XYZ points and an RGBA color. An optional `component` limits drawing to nodes with that component. Keep each package within 1024 line segments.
4. Define components with scene-format `fields` and an `icon` of `Entity`, `Mesh`, `Light` or `Prefab`. Tools have a label and an optional F10 through F12 shortcut. The script editor owns those keys while open. Use `{"Translate":[0,1,0]}` for a menu action. For an inspector action supply `"property":["Light","power"]` and either `{"Step":1}` or `{"Set":{"Number":2}}` as the action. Use up to 32 tools. Give each property and shortcut one owner.
5. Share the folder directly. Installation skips `.git` and `target`, rejects links and refuses to overwrite an installed package. Back up and remove the old folder before replacing it. No account or server is required.

## Build a native plugin

1. Only enable native code you trust. A short-lived child process isolates library crashes. It has your file and network permissions. Review enabled names before opening someone else's project.
2. Run `cargo build -p amper_plugin --example diamond`. Copy the resulting dynamic library from the build's `debug/examples/` folder into the installed diamond folder. In its manifest replace the entire `extensions` member with `"library":"libdiamond.so"`. Use the actual filename on your platform.
3. Review the binary. Run `amper plugin trust examples/editor diamond` and reload. Each path and build needs separate approval. The host checks a SHA-256 digest against approvals in `~/.config/amper/trusted-plugins`. Delete the approval files to revoke future loads. Disable the plugin to discard its loaded copy. If a reload fails, the last working registration stays active until you disable it or close the editor.
4. Start your own Rust cdylib from `crates/amper_plugin/examples/diamond.rs`. Export `amper_plugin_v1` with the C calling convention. An empty UTF-8 C string requests the extensions object as JSON. Return a NUL-terminated pointer valid until process exit. Return null for an error. Keep each response within 4 MiB and each request under two seconds.
5. Use `{"Native":"center_x"}` as an action to run Rust on each selected entity. A request starting with `@` gives the path to a temporary JSON file containing `tool`, `entity` and `property`. Return the edited entity. The editor runs the tool in the background. It takes the components and transform and commits the selection together if the original selection and data still match. Try **Center X** in the native example. Click its diamond to run the same tool. Set a gizmo's `click` to a tool label to bind your own action.
6. Set `"on_selection":true` on a native dock. Its first display and subsequent selection changes send an `@` request with `event` set to `selection`, the dock title in `dock`, node IDs in `scene` and selected entities in `selected`. Return a JSON string to display. Tool events include `event` set to `tool` and the entity `id`. Both events provide a private `state_dir` to share data across requests until unload or successful reload. Keep state separate from library files. Requests may overlap.
7. To import a scene, register an extension such as `"imports":["mapx"]` in that object. An absolute path request gives the absolute input path. Read it and return an Amper scene document as JSON. Run `amper plugin import examples/editor level.mapx examples/editor/scenes/level.json`. Use a fresh output filename. The native diamond example imports a .xyz file containing three space-separated coordinates.

For scripted actions, custom widgets, managed imports and compound edits, follow [Build an editor tool](editor-tools.md).
