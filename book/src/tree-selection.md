# Organize a scene tree

1. Run `amper editor examples/editor/project.json studio.json`.
2. Fold **stage**. Pick the block in the viewport. The tree opens its parents and scrolls to the active row. A bright left edge marks that row. Other selected rows have a darker fill.
3. Click **block** and Shift-click **upright**. Use Shift+Up or Shift+Down to change the range. Folded children stay out of the range. Ctrl-click toggles one row.
4. Right-click **stage** and choose **Duplicate**. Find **stage_2** just after **stage**. Its children keep their names and positions. If you added a linked prefab, the copy keeps its link. Press Ctrl+Z to undo.
5. Click **block**. Press Ctrl+C, then Ctrl+Shift+V to paste a sibling. Check the proposed name. Use Up and Down to read long lists. Press Esc to cancel or Enter to accept.
6. Press Ctrl+Z if you accepted the copy. Select **block** and cut it with Ctrl+X. Select **upright** and press Ctrl+V. The block becomes a child of upright. Press Ctrl+Z twice to undo the paste and the cut.
7. Select **upright** and press Ctrl+Up. Its path stays the same. Drag to a row edge to insert at the amber bar. Drop on the outlined middle to make the row a parent.
8. Press Ctrl+S. Reopen the scene to check the saved order.

## Work with several branches

1. Select two siblings. Use Up or Down to move the thin cursor without replacing the selection. Space selects that row. Ctrl+Shift+Up or Down adds a visible range. Reverse direction to shrink it.
2. Right-click a selected row or press the Menu key over the tree. Use the arrows and Enter to choose a command. Esc closes the menu. In a short window, scroll or click **More actions**.
3. Press Ctrl+D to duplicate in place. D alone offsets copies by one unit along world X. Copies appear together after the last selected sibling in each parent. Ctrl+C and Ctrl+X also keep branches in scene order.
4. Pick one destination. Ctrl+V appends children. Ctrl+Shift+V inserts after that sibling. Paste applies immediately when names are free. A name collision adds a suffix such as `_2`. Check the paths before pressing Enter.
5. Keep the editor open to retain prefab links. Reloading clears the local link data. Other applications receive resolved JSON. If the system clipboard is unavailable, paste from the editor’s local copy before reloading the scene.
6. Drag near the top or bottom to scroll. Pause over a folded row to open it. The top and bottom quarters of a row insert siblings. The middle half makes the row a parent.

## Recover an edit

1. Click the eye on an entity. Save and reopen the scene. Its branch stays hidden. Undo the visibility change before closing if you want it to stay visible. Shift-click the eye for a session-only mask. Folder rows without an entity always use that mask.
2. Right-click a linked root or child. Choose **Inspect prefab source**. Scroll through the saved source values. Press Escape to return to the instance. Copy the whole root to keep links within the editor. Make the instance local before copying an inherited child by itself.
3. Visit two objects. Fold the first object’s parent and filter the tree to the second. Use the Inspector’s back arrow. The tree opens the first object’s parents and clears a filter that hides it.
4. In the live editor, drag a numeric label and press F3. Reopen with F3 and check that the starting value returned. An external reload discards previews and starts a new undo history.

## Assign a scene reference

1. Give a reflected component an `amper_edit::NodeRef` field. For a restricted target, insert `amper_edit::Field::node("", "Light")` in a component’s field map.
2. Click the field and search for a scene path. Choose a result or click a compatible tree row. Choose **(None)** to clear it.
3. Rename or reparent the target. Its reference moves with it. Undo restores the old path and the old reference together.

4. Duplicate a branch that contains both the reference and its target. The copy points at its own target. A reference to an object outside the duplicated set keeps its original path.
5. Copy and paste several branches together in the same editor to keep their links to one another. After reload, the clipboard still identifies copied targets by their original paths. Older clipboard documents without source paths keep references unchanged. Check prefab links before saving in another session.
