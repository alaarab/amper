# Test a server handoff

1. Derive `Serialize`, `Deserialize` and `PartialEq` on the world you pass
   to `serve`. The equality bound also applies without a handoff file.
   Use an enum for a pending decision. JSON writes both
   `Some(None)` and `None` as `null`. Keep floating-point values finite.
2. Set `SERVER_HANDOFF=match.json` and start your server. Play a turn.
   Stop it with Ctrl+C. Check that it exits successfully.
3. Copy the file. Restart the server and check the tick and player state.
   Play another turn and stop again.
4. If the server reports a JSON error or a changed world, keep the old file.
   The server reads the new bytes back into your world type and checks
   equality before replacing the file. A failed check leaves the last
   checkpoint intact. Progress since that checkpoint is lost.
