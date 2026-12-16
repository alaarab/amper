# Work with scene branches

1. Select a parent in the hierarchy. Click **+** or press Ctrl+N.
2. Type part of a template name. Use the arrows and Enter to create it. Choose **Empty entity** for a bare node. Escape cancels.
3. Drag a prefab from the asset browser onto a parent. Check the destination above the tree before releasing. Ctrl+Z removes the whole instance.
4. Combine filters such as `type:light component:Light warning`. Try `locked` or `locked:false`. The count excludes dimmed ancestors.
5. Click a warning triangle to select the entity. When the host supplies a field path, the inspector opens the component and highlights the field.
6. Select several objects and press F. The camera fits them between the docks. Gold marks the active object and cyan marks the others.
7. Press W and drag a colored tab to move in a plane. Press E and drag a ring to rotate. Press R and drag the center to scale uniformly.
8. Right-click a branch and choose **Export and link prefab**. The editor writes a new file beside the scene. Undo restores the original entities and keeps the file for redo.
9. Expand an instance. Purple chains mark read-only children. Hover to see the source and path. Right-click the root or a linked child and turn on **Editable Children** for this session. Green chains mark children you can override.
10. Choose **Make Local** on the root or a linked child before renaming or moving inherited children. Ctrl+Z restores the links. Export requires a real root entity and no existing links. Make nested instances local first if you want a standalone snapshot.

## Tips

1. Use `.prefab` or `.prefab.json`. The asset browser also recognizes JSON files under prefab roots. Restore moved files and missing source paths before reopening the scene. New children in a source require a fresh instance.
2. Separate search terms with spaces. Combine names with `type:mesh`, `prefab:crate`, `component:Light`, `warning` or `locked`. Locks include ancestors. Use `:false` for the opposite state. Press Ctrl+A in the search box to clear it.
3. The desktop editor flags negative Light power. Custom hosts supply validation, a reason and a field path.
4. Press G for free movement or snapping. Press P to switch between the selection center and the active pivot. Press L to switch between local and world axes. Escape cancels a drag.
5. Move, rotate or scale an instance root to transform its linked children. Local branches keep their own world transforms. Canceling a drag preserves redo history. Export and Make Local preserve unrelated scene text when the entity IDs stay the same.
6. Scaling a root stretches each linked child along its rotated axes. The scene stores position, rotation and scale, so a transform that would shear a child keeps its axis lengths and approximates the shape.
7. Select one or more instance roots and press D. The copies appear beside their originals with their child links intact. Undo removes all copies together.
