# Inspector controls

1. Click a color swatch. Drag in the square to set saturation and brightness. Drag the hue strip and the alpha bar.
2. Use Left and Right for one degree of hue. Use Up and Down for one percent of brightness. Hold Shift with Left or Right for saturation, or Up or Down for alpha. Type a six or eight digit hex color to replace the value.
3. Press Escape or click outside to discard the preview or Enter to keep it. Undo restores the whole selection.
4. Click an asset path. Type part of the name to filter the asset dock. Check the dock search filter. Use Up or Down to highlight a visible match. Press Tab to complete it and Enter to apply it. You can also click a matching tile. Supported images, meshes and prefabs show a thumbnail beside the path.
5. Use the header arrows to go back and forward. Click the counter to browse past objects and jump to one. Each object remembers its scroll position.
6. Right-click a component field. Choose Pin field or Unpin field. The field moves above Transform and stays there when you fold its component. The project keeps your pins in `.scratch/inspector-pins.json`.
7. Select objects with different scalar values. Read the minimum and maximum in the well. Type `+=2` or `-=2` to keep their differences. Drag a numeric label to adjust all values together. Dragging a slider track sets one absolute value for all objects.
8. Click the asset label to see how many fields use it in this scene. Click Make local (Copy × 2 for two objects) to copy the file for each selected object. Press Escape to cancel a pending copy. Undo restores the references. The copies stay on disk for redo.
9. Select one object with a `Vec<i64>`, `Vec<f64>`, `Vec<bool>` or `Vec<String>` field. Click the count to fold or expand. Use the arrows for pages of 12. Click + on the header to append, + beside a row to insert, or × to remove. Drag an index to another index to move its value. Hold the drag and press Page Up or Page Down to cross pages.
10. Use a `BTreeMap<String, T>` with the same scalar types for a dictionary. Click + in the header, type a unique key and press Enter. Click a key to rename it or its value to edit it. Click × to remove a pair. Undo restores both parts. If the key already exists, correct it or press Escape. The old value stays intact.
11. Click a Boolean value to switch it. String and key editors open with the current text. Press Ctrl+A to clear it before typing a replacement.

## Check a shared edit

1. From the repository root, run this Python 3 snippet once. It creates a private studio project with two instances of one prefab. It stops if the directory already exists.

```python
from pathlib import Path
import json
import shutil

project = Path(".scratch/inspector-demo")
project.mkdir(parents=True, exist_ok=False)
scenes = project / "scenes"
scenes.mkdir()
shutil.copy("tests/art/bobbin/reference.png", project / "paint.png")
manifest = {"scene_roots": ["scenes"], "asset_roots": ["."], "prefab_dirs": ["scenes"]}
(project / "project.json").write_text(json.dumps(manifest))

def field(kind, value, limits=None):
    return {"kind": kind, "value": value, "range": limits}

studio = json.loads(Path("examples/editor/scenes/studio.json").read_text())
base = studio["stage/block"]
base["components"]["Appearance"] = {
    "asset": field("String", {"Asset": {"path": "paint.png", "extensions": ["png"]}}),
    "copies": field("i64", {"Int": {"value": 3, "step": 1}}, [0, 15]),
    "light.power": field("f32", {"Number": 0.8}, [0, 1]),
    "tint": field("Color", {"Color": [1, 0.5, 0, 1]}),
    "levels": field("levels", {"Array": {
        "element": {"Int": 0}, "items": [{"Int": i} for i in range(26)]
    }}),
    "names": field("names", {"Dictionary": {
        "element": {"Text": ""}, "items": {"zone": {"Text": "West"}}
    }})
}
prefab = "block.prefab.json"
(scenes / prefab).write_text(json.dumps(base, indent=2))
studio["stage/block"] = {"prefab": prefab, "overrides": {}}
studio["stage/upright"] = {"prefab": prefab, "overrides": {
    "translation": {"0": -1},
    "values": {"Appearance": {"copies": {"Int": 12}}}
}}
(scenes / "studio.json").write_text(json.dumps(studio, indent=2))
```

Open the sample with a built `amper` binary.

```sh
amper editor .scratch/inspector-demo/project.json studio.json
```

Select `stage/block` and `stage/upright` in the tree. Their Copies fields start at 3 and 12.

2. Check for `3..12`. Click the upper step arrow on an integer field with step 1. Check for `4..13`. Undo once.
3. Drag a label past one field’s limit. Both objects should keep their starting values. Enter a valid offset, save and reopen. Check that the prefab file is unchanged.
4. Pin a field inside a group. Fold the component and reopen the project. Check the path above the pinned field. Visit two more objects, delete the middle one and go back. Check the restored scroll position.

Capture this two-object example without clicking any fields.

```sh
amper editor .scratch/inspector-demo/project.json studio.json --screenshot selection .scratch/demo.png
```

## Try the edge cases

1. Change Copies and undo it. Open Tint, drag the alpha bar and press Escape. Redo should restore the Copies change.
2. In Asset, try entering `project.json`. The PNG field should reject it. Pick `paint.png` from the dock.
3. Select just the block. In Levels, type a word into an integer row and press Enter. Correct the error or press Escape. Drag index 0, press Page Down and drop on index 13. Undo the move.
4. Add a second Names entry called `zone`. Check that the duplicate error leaves `West` intact. Type a different key, then undo. A prefab override saves the whole collection.
5. Scroll the block to the last field. Visit the upright and scroll halfway down. Click the header counter and choose the block. Check that the last field comes back into view.
6. Make the image local. Only the selected file is copied. Files referenced inside a resource stay shared. Undo relinks the original and leaves the copy available for redo.
