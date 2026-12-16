# Save a name as the player types

1. Follow [Edit single-line text](editing-text.md) to bind a name field.
   Add `"on":{"change":"rename"}` to the field.
   Give the Save button `"on":{"activate":"save"}`.
   If you use a separate text context, bind `ui_pointer` in a context
   that stays active while typing. See the `browser_check` example.
2. At the start of `Game::ui`, call `cx.ui.clear_actions()` once.
   Then call `menu.dispatch(cx.input, cx.ui)`.
3. Walk `cx.ui.actions()` in order. Use `cx.ui.action_name(action.name)`
   to find `rename`. For a list, copy `action.index` before borrowing
   the model. Read the name from that row before reordering the list.
4. On `save`, read the bound name from the model. The button may already
   have focus. Try typing the last letter and clicking Save straight away.
   Check that the saved name includes the letter and that the next frame
   does not report the same change again.
