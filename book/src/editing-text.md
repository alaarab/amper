# Edit single-line text

1. Declare a text slot with `ui.model().declare("name", Kind::Text)`.
   Bind a `text_input` to `name`. Give it a fixed width and leave wrapping off.
2. Focus the field. Try pasting a name with an emoji in the middle.
   On native platforms, keys already held for gameplay do not type repeats into
   the newly focused field. Release each key to type with it again.
   The field holds 1024 UTF-8 bytes. An edit uses the space left after
   removing the selection. Any part that does not fit stays out of the field.
   Check `ui.take_edit_rejected()` to tell the player when an insertion was cut short.
   Cut keeps the selection if the clipboard reports a failed write. Custom clipboard
   providers that can fail should report the result through `Clipboard::try_copy`.
   On desktop, hold Ctrl (Option on Mac) and press Left or Right to move by word.
   Press Ctrl+Z (Command+Z on Mac) to undo and Ctrl+Y or Ctrl+Shift+Z to redo.
   Typing goes back a word at a time. The field remembers 64 steps and forgets
   them when game code changes its text.
3. Load a value with line breaks. Each separator appears as a space.
   A carriage return followed by a newline takes two spaces.
   Edit the next word in a browser. The model keeps the original separators.
4. For a list, declare `ui.declare_item_field("items", "name", Kind::Text)`.
   Declare and fill the slot on each row. Bind the row's input to that field.
   Give each row a unique key with `set_key` before you reorder the rows.
5. Edit a row and tab to the next one. Read the new name from
   `ui.model().item(items, index).text(name_slot)`. Scroll away and back.
   The name stays with its row. Use `replace_text` to change a focused field
   from game code. Writing back the current value keeps undo and redo in an
   ordinary field. Use `reset_text(slot, "")` to forget both even when the
   player already emptied the field. Every game write to a masked field
   clears both histories.
6. Mark sign-in fields so the platform can fill them. Set `"autofill"` on a
   `text_input` to `"username"`, `"password"` or `"new_password"` (a password
   being chosen, on a create-account form). A field with `"password": true`
   and no `autofill` counts as `"password"`; `"off"` opts a masked field out,
   such as a PIN. On iOS a username field and a password field on the same
   screen form one sign-in form, so AutoFill fills both at once. A field that
   appears while the other one is edited joins the form.
   In a browser, ending editing or closing the form clears the hidden input.
   A temporary change of browser focus still allows a password manager to fill the field.
   Clear the model separately with `reset_text` when the form no longer needs the value.
   Returning to a masked field keeps its text. The first key inserts at the
   caret or replaces just the selection.
   On iPhone and iPad, a `"new_password"` field stops being edited when the game goes to
   the background. It keeps its text, and a tap opens the keyboard again.
7. Try the field on a touch screen. The on-screen keyboard opens with the field
   and closes when the player touches anywhere away from a control or closes the
   keyboard itself. The field keeps its text. Call `ui.end_editing()` to close
   it from game code, such as after sending a chat message.
