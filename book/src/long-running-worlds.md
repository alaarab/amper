# Test a long-running world

At 60 ticks per second a world reaches tick 16,777,216 after about
77 hours and 40 minutes. You can test this boundary in seconds.

1. Stop a test server and copy its [handoff file](dedicated-server.md).
2. In the two-runner example, set `world.tick` in the copy to `16777215`.
   Keep the same seats and content generation.
3. Start the server with the copy. Connect both players and move them.
   Check that both clients see both players move.
4. Stop the server, restart it with the new checkpoint and reconnect.
   Check that the clock continues from the saved tick.

The wire format now carries all 32 bits of a world tick. Update clients,
spectators and servers together. Bump your protocol version when deploying
the change. The simulation still needs a plan for the end of its `u32`
clock, about 829 days at 60 Hz.
