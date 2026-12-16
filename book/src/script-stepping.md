# Step through a script

1. Select an entity and press **F3**. Click **+ Attach** to attach the scene script.
2. Click the line number of a statement in `physics_process`.
3. Press **F10**. When execution pauses, check the locals below the code.
4. Tap **F4** once. Execution pauses at the next executable line. Check which
   values changed. While the script has focus, **F4** also works in the hot editor.
5. Press **F10** to continue to the next breakpoint or finish the tick.

## Stop inside an imported function

1. Save the script. Put the cursor on the function name in a call such as
   `m::twice(2)` and press **F12**.
2. Click a line number inside the function. Press **F6** to return to the call.
   For nested imports, press **F6** once per jump.
3. Press **F10** to run the caller. When the imported source appears, press
   **F4** to step through it.
