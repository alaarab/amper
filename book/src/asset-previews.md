# Preview effects and UI screens

1. Run `cargo run -p amper_tools --bin amper -- editor examples/editor/project.json studio.json` from the repository root.
2. Press **F6** for effects or **F7** for UI. Use Left and Right to change files. The editor finds JSON files under the project's asset, prefab and scene roots. Reopen the panel to scan for new files.
3. Press **1**, **2** or **3** for low, medium or high quality. The setting also applies after you return to the scene. Press Escape to return to the scene.

## Tune an effect

1. Open **F6**. Press Tab to step through the recipes in a file.
2. Press Space to pause or resume. Press R to restart. L toggles looping at the recipe's lifetime. Minus and plus change playback speed. Up and Down zoom. A and D orbit. Home resets the view.
3. Press I to inspect the next process layer. Use Page Up and Page Down to read long fields. Orange marks the origin and spread of a burst or the box of a volume emitter. The arc shows direction. Its radius is a guide. Segment anchors span two metres. Area anchors use one metre. A recipe with a trail moves all its layers along a sample path. Without a rig, sockets use a point and a synthetic tip. Press B to hide or show guides.
4. Press L to choose one shot and R to play it once. Watch the green box follow the rendered quads.
5. Press G to measure one lifetime. A separate simulation samples 97 frames. Press G again to cancel. Press V to switch between live and lifetime bounds. The box covers all rendered quad layers. At 1050 pixels wide or more, read the minimum and maximum corners in metres. This estimate covers the current view and seed. It can miss brief events and excludes meshes. The result stays in the preview. Moving the camera, reloading the recipe or changing quality clears it.
6. Open `examples/editor/sparks.json` in a text editor. Change the first count from 64 to 32 and save. The preview restarts with 80 particles. An invalid save shows an error and keeps the last valid recipe.

## Check a layout

1. Open **F7**. Compare the phone, tablet, desktop and 4K views. Each uses automatic scaling and shows the matching size class from the screen. A screen without a match shows `base`. The four resolutions are fixed. Click any device heading to enlarge it. Click the heading again to compare all four.
2. Check the green safe area. The shaded bars reserve space on mobile devices. Use Up and Down to scroll the list of clipped nodes and overflowing text. All four views share a quad limit. If a view reaches it, inspect a smaller fragment to see the missing content.
3. Click a widget. A click picks the top visible widget. To inspect a covered sibling, hide the covering widget in the screen file. Press Backspace to inspect its parent. Use Page Up and Page Down to read size rules, padding and the source pointer. Orange marks the selected device. Blue shows the same widget on other devices.
4. Press B to hide or show the guides. Read the four gaps along the parent edges. Negative gaps mean the widget extends outside the parent. A cross marks an absolute anchor. Flow children use parent corners instead. Click outside to clear.
5. Open `examples/editor/menu.json`. Find `location` and reduce its phone width from 306 to 96. Save to see the warning. Restore 306 and save again to clear it. The preview keeps named selections on reload. An invalid save leaves the last valid layout visible.
6. To preview a fragment, put its JSON file in a project root. The editor uses its default arguments. For required arguments, preview a screen that supplies them. The preview does not register project dependencies automatically. Save the screen again after changing a dependency.

## Capture a review image

1. Run `amper editor examples/editor/project.json studio.json --screenshot vfx sparks.png`. The capture pauses the first effect at 35 percent of its lifetime.
2. Run `amper editor examples/editor/project.json studio.json --screenshot ui layout.png`. Each command selects the first matching file in path order.
