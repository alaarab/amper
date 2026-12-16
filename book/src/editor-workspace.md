# Work with several scenes

1. Run `amper editor examples/editor/project.json studio.json`.
2. Press Ctrl+O or click **+**. Type part of a scene name. Press Enter to open it.
3. Click a tab or press Ctrl+Tab to switch scenes. An asterisk marks unsaved changes. Press Ctrl+W to close a tab. Keep one scene open.
4. Click **History**. Choose an earlier edit to undo the steps after it. Choose a later edit to redo them. A new edit replaces the redo branch.
5. Press Ctrl+Shift+P. Type a few words such as `save all`. Use the arrows and Enter to run a command. Escape closes the list. Use Command on macOS.
6. Search the command list for **Script editor** (F3) or **Cinematic sequencer** (F9). Close the sequencer before switching scenes.
7. Choose **2D** to edit world-space XY positions. Drag a point or axis handle. Click overlapping points to cycle the selection. Drag with the middle button to pan. Click an empty spot to move the selection. Click X or Y to constrain placement. Click **Grid step** to change the snap distance, use the wheel to zoom, and press Escape to return to 3D. In a wide window, use **+** and **−** in the scene list to build a selection. The last selected point is the pivot. Drag **R** or **S** sideways to rotate or scale the group. Use the Transform buttons to adjust position by one grid step, rotation by five degrees, or both XY scales by a factor of 1.1. Sx shows the active X scale. Pick an origin or a projected box or sphere collider. It preserves depth and shares scene undo.

## Change project settings

1. Click **Project**. Choose a category. Select a value or the last row to add one.
2. Use Backspace to edit. Ctrl+A clears the field. Enter saves to `editor_settings` in the project file.
3. In **Input Map**, enter `jump=Space,GamepadSouth`. In **Physics Layers**, enter `1=World`. Layer numbers run from 1 to 32. In **Autoloads**, enter a name and an existing project path such as `Music=scripts/music.lua`. Enter an empty value to remove a binding, layer name or singleton.
4. Set rendering quality to `low`, `medium` or `high`. Set vsync to `on` or `off`. Set the window width and height in pixels. Choose `windowed`, `borderless` or `fullscreen` for the mode.

Rebuild after changing settings. New blank, third-person and top-down starters read the display mode, resolution, vsync, quality and button mappings from the project at build time. The move axis stays in `actions.json`. The platformer reads quality, vsync, mode and window dimensions. Other settings are project metadata. Your startup code must apply physics layers and load singletons. You can register a local `.amp` path here.

## Manage assets

1. Select a folder in **FileSystem**. Type in the filter or use **Files** to choose an asset type. Drag a tile into the viewport.
2. Select a tile and open **Files**. Choose **Toggle favourite**. Click the favourite later to reveal it.
3. Save your scenes. Choose **Rename / move**. Enter a project-relative path in an existing folder. Keep the extension. The editor updates typed asset references in JSON and reloads open scenes. Keep assets in a declared asset root. A move fails if another root hides the destination. If a concurrent write prevents rollback, keep both copies. Compare the affected documents with version control before removing either copy. This clears undo history. Keep JSON and glTF documents in their original folders. GLB and glTF models move with their adjacent `.anim.json` sidecar. Choose **Undo last move** in Files to reverse the most recent move in this session. The editor also refuses a destination that has a sidecar or would hide an existing reference. The editor reports matching filenames in scripts before moving. Check paths built dynamically yourself.
4. Select a PNG texture. Click **Import**, choose its usage and click **Reimport**. The editor writes a compressed KTX2 texture to `.imports` and refreshes the browser. For a GLB model, select the maximum texture size to build a ZPAK file. The catalogue reads the derivatives. The scene preview also uses imported models. Source content, import settings, animation sidecars and external glTF buffers and images determine cache validity. Reimport after changing any of them. Other asset types can refresh the browser preview.

## Export a build

1. Click **Export**. Choose **Edit preset** below a platform. Keep the platform name and equals sign. Add space-separated arguments. Quote paths that contain spaces. Press Enter.
2. Choose the platform row to run `amper export <platform>` from the project directory. Reopen the dialog to see the last result. This needs a build of the CLI that includes the export command. To use a separate build, set `AMPER_EXPORT_CLI` to its absolute path before starting the editor.

## Find the other tools

1. Press Ctrl+Shift+P. Search for **Debugger**, **Offline help**, **Manage plugins** or the label of an enabled plugin tool.
2. Choose **Visual shader** to edit the selected shader graph. With no graph selected, the editor uses a sibling of the scene ending in `.shader.json`.
3. Choose **Blockout** to edit a sibling ending in `.blockout.json`. Both resource editors open in separate windows.
4. Save resource edits with **Save all scenes** before changing tabs. Switching tabs closes the trial script panel. F3 opens the new scene's script.
