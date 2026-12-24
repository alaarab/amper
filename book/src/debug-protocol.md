# Record and inspect a game

1. Build your game's native executable with the current client. Run
   `amper profile ./my-game --out run.ndjson -- --windowed`.
   A build without debug assertions has no debug link. Turn on
   `amper_client`'s `debug-link` feature to profile an optimized build, and
   never ship a game with it.
   Everything after `--` goes to the game. Both options are optional.
   Close the game to finish. The default file is `profile.ndjson`.
   Choose a new file each time. The recorder refuses to overwrite a file.
2. Read one JSON object per line. Start with `data.ns` on frame messages.
   It measures CPU time from the start of the client frame through rendering
   and scene collection, before writing the packet. Add a scope around work
   with `let _scope = amper_client::debug::scope("pathfinding");`.
   Keep the guard alive until the work ends. Each worker gets its own thread ID.
3. For allocation counts, enable the client's `heap-scopes` feature.
   Install the wrapper once in the executable.

   ```rust
   use amper_client::core::heap::Scoped;
   #[global_allocator]
   static HEAP: Scoped<std::alloc::System> = Scoped::new(std::alloc::System);
   ```

4. Export your game state. The default view shows the current scene's draw
   list with frame-local IDs. It is read-only. For persistent IDs, return one
   node per entity. Use a unique string ID, a parent ID or null for roots,
   a display name and a JSON object of components. Add these methods to
   your Game implementation. Here the game holds an integer field called
   `health`. Validate every write before changing the simulation.

   ```rust
   fn debug_tree(&self) -> Option<Vec<amper_client::debug::Node>> {
       Some(vec![amper_client::debug::Node {
           id: "player".into(), parent: None, name: "Player".into(),
           components: serde_json::json!({"stats":{"health":self.health}}),
       }])
   }

   fn debug_edit(&mut self, e: amper_client::debug::Edit) -> Result<(), String> {
       if e.id == "player" && e.path == "/stats/health"
           && let Some(n @ 0..=100) = e.value.as_i64()
       {
           self.health = n as i32;
           return Ok(());
       }
       Err("unknown field or invalid health".into())
   }
   ```

## Connect a panel

1. On native, listen on an ephemeral TCP port on 127.0.0.1.
   Launch the game with `AMPER_DEBUG_PORT` set to its decimal port.
   Accept one connection. The client connects once at runtime creation.
   Both directions use UTF-8 JSON followed by LF. The CLI uses this same
   transport. It allows 60 seconds to connect and 60 seconds of silence.
   Disconnecting resumes play. Use a trusted local machine.
2. In a browser, embed the game in a same-origin iframe with
   `?amper_debug=1`. Exchange JSON strings without LF using postMessage.
   Send to `iframe.contentWindow` with `location.origin` as target origin.
   Check the sender window and origin on receipt. The game accepts only
   its same-origin parent. Without opt-in both bridges stay off.
   Acknowledge each packet and send a heartbeat every second while paused.
   Both use the exact string `{"op":"ack"}` without spaces. The game
   defers queued commands until replies and snapshots fit. It
   allows eight unacknowledged packets and resumes after five seconds
   without an acknowledgement. Acknowledgements get no reply.
   For the [native editor](debug-browser.md), use the port instead of 1.
   Connect to `ws://127.0.0.1:PORT/amper` from a local HTTP page.
   Exchange one JSON text message per packet. Acknowledge each packet.
   Idle WebSockets can stay paused. If a packet is outstanding and no
   acknowledgement arrives for 30 seconds, the client detaches on its next poll.
3. Expect version 1 packets. Ignore unknown fields. Send at most 32 commands
   per batch and keep the batch under 64 KiB. Wait for all replies
   before sending another batch. Keep reading during pause. If the
   connection stalls, commands or replies can be lost. Inspect the
   current value before retrying a write. Commands run in order before
   simulation. Each gets a reply like
   `{"v":1,"type":"reply","paused":true,"error":null}`.
   An error string means the operation failed.

   | Send | Effect |
   |---|---|
   | `{"op":"pause"}` | Freeze the game and cancel queued steps. |
   | `{"op":"step"}` | Advance one client frame and stay paused. Real clocks use about 1/60 s. Fixed clocks keep their step. |
   | `{"op":"resume"}` | Continue without catching up paused time. |
   | `{"op":"subscribe","every":30}` | Set the tree interval in frames. Zero selects on-demand only. |
   | `{"op":"diagnostics"}` | Request a snapshot in a single reply under 4 MiB. Read `diagnostics.stack` and `diagnostics.memory`. Unsupported memory reports are null. |
   | `{"op":"inspect"}` | Request a fresh tree, including while paused. |
   | `{"op":"edit","id":"player","path":"/stats/health","value":80}` | Pass a JSON Pointer relative to components and a typed value to the game. |
   | `{"op":"history","frame":42}` | Return a history packet with data instead of a reply, or an expired-frame error. |

4. Replace the tree when it is non-null. A null tree keeps the previous
   snapshot. By default the game samples on the first frame, every 30
   frames and after pause, step, resume, edit or inspect. History and
   subscribe do not force a refresh. An empty array clears the tree. Return None
   to show up to 4096 model submissions instead. Their IDs identify slots
   and may refer to different objects after a redraw. During pause the
   fallback shows the last sampled draw list. Choose an interval of one
   before pausing for an up-to-date fallback. Step to redraw after edits. A paused command batch
   yields a scene packet with null data. A frame packet looks like this.

   ```json
   {"v":1,"type":"frame","paused":false,"lost":0,"tree":[{"id":"player","parent":null,"name":"Player","components":{"stats":{"health":80}}}],"data":{"frame":42,"interval_ns":16666667,"ns":3200000,"scopes":[{"thread":2,"depth":0,"name":"simulate","start_ns":100,"ns":80000}],"dropped":0,"passes":[],"monitors":{"entities":1,"draws":4,"allocations":null,"live_bytes":null,"peak_bytes":null,"sent":0,"received":0}}}
   ```

5. Index data by frame ID. IDs increase and can skip. History retains 120
   frames without trees. A custom Session can set capacity from 1 to 4096.
   Use interval_ns for wall time between starts, including pauses. Zero
   marks the first frame. Depth starts at zero for outer scopes.
   Sort scopes by thread and start offset in nanoseconds. Durations include
   children. Scopes crossing a frame boundary are omitted. Each frame stores
   up to 8192 scopes and counts excess scopes in dropped.

   The client reports CPU stage totals as children of `render` on the same
   thread. It omits stages with no measured time. The offsets lay out
   `prep`, `shadow`, `opaque`, `transparent`, `vfx`, `ui`, `post`, `finish`
   and `submit` from the start of `render` in that order. Each duration
   combines all work for that stage. Use the offsets for display only.
   Totals can overlap and are clipped to the parent interval.
6. Join each pass by its own frame ID. WebGPU timestamp results can arrive
   in later packets. A delayed batch uses
   `{"v":1,"type":"passes","passes":[{"frame":41,"name":"Post","source":"gpu","ms":0.5}]}`.
   Append those samples to frame 41. A history lookup already includes
   results received before the lookup. Missing results mean unavailable or still pending.
   Mobile, Medium and High allow two, three and four staging buffers of
   192 bytes each. Busy pools skip samples. WebGL2 and devices without
   queries report CPU encoding intervals between pass markers in milliseconds.
   Keep CPU and GPU series separate.
7. Plot draws and entity counts directly. Without a game tree, entities counts
   submitted instances. Export debug_entity_count for a live count between
   snapshots. Otherwise the last exported tree count is reused. Network bytes are cumulative totals summed across
   links simulated that frame. Sample each link once per frame. Skipping
   a link omits its totals and simulating twice counts it twice. Totals
   may reset on reconnect. Heap bytes are
   live and peak requested bytes. Allocations count successful fresh requests
   since process start. Difference successive counts for a rate. Without
   heap support the three memory fields are null.


## Check recording completeness

1. Read the cumulative `lost` count on frames and on the final
   `{"type":"end","v":1,"lost":0}` packet. A full queue or an oversized
   packet drops a whole message. Native queues at most 4 MiB of unsent
   bytes. Keep individual packets below 4 MiB. Request history for missing
   frames. The recorder reports missing end markers and packet loss as errors.
2. On a timeout the recorder leaves the game running. A disconnected
   session needs a new launch. Native shutdown gives pending GPU queries
   250 ms. Unfinished samples may be absent. Compare frames by CPU time with
   `jq -s 'map(select(.type=="frame").data) | sort_by(.ns) | reverse | .[:5]' run.ndjson`.
