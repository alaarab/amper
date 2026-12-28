# Deterministic rules and netcode

Amper separates what happened in the game from how it is drawn and how it travels. The rules live in a plain Rust
value, the network layer replicates a quantised view of that value, and the client predicts only the seat it
controls. This chapter describes those contracts and the code that implements them. It covers the engine parts
only; a game supplies its own world, inputs and replicated types.

## Rules

A game implements one trait:

```rust,ignore
pub trait Rules: Sized + 'static {
    /// Map, seats, mode, defs.
    type Config;
    /// One seat's command for one tick.
    type Input: Copy + Default;
    /// Facts for presentation, stats and highlight search.
    type Event;

    fn new(config: &Self::Config, seed: u64) -> Self;
    /// Advance one tick. `inputs` has one entry per seat. Events are appended, never cleared.
    fn step(&mut self, inputs: &[Self::Input], events: &mut Vec<Self::Event>);
    fn tick(&self) -> Tick;
    /// Canonical hash of the whole state, built with [`crate::Hasher64`].
    fn hash(&self) -> u64;
}
```

`Tick` is a `u32` and `Seat` is a `u8`. The engine does not force a tick rate, though the examples and tools use 60
ticks per second. Tick 0 is the state before the first step. `step` receives one input per seat; a game that has
no input for a seat supplies its default. Events are appended to a caller-owned vector and the game decides what
they mean. The shell does not interpret them.

The trait is deliberately small. There is no schedule, no system ordering and no world access from outside. A
rules world is a struct the game owns, which makes it easy to construct in a test, hash and compare.

## Determinism

Determinism is a contract, not a hope. `amper_core` provides the pieces and the rest of the workspace enforces the
rules:

- **Transcendentals go through `amper_core::det`.** The module uses pure-Rust ports of the glibc algorithms and
  the `libm` crate. `f32::sin` and its relatives are banned by the workspace lints because the native and wasm
  implementations can differ by an ulp.
- **`min`, `max`, `clamp` and `round` follow .NET semantics.** Rust's `f32::min` does not promise which zero comes
  back for `-0` and `+0`, and `f32::round` rounds halves away from zero. The .NET-compatible versions keep a ported
  rules world bit-identical.
- **No NaN in state.** WASM does not preserve NaN payload bits, so a rules world must reject non-finite inputs and
  keep every value finite. `det::is_finite` and `Vec2::is_finite` are available for those checks at the boundary
  where inputs are decoded.
- **No unordered iteration.** Rules use sorted vectors, `BTreeMap` or an insertion-ordered map with a fixed hasher.
  Iterating a `HashMap` would make the result depend on the hasher seed.
- **No wall clock, threads or SIMD intrinsics inside a match.** Randomness comes from seeded streams; `Rng` is a PCG32 stream
  that a game uses for bots and content, not something a step may consult implicitly.
- **Overflow behaviour is explicit.** Wrapping arithmetic is used in hashing and RNG where it is intended; the test
  profile keeps overflow checks on.

Native and wasm32 both compute `+ - * /` and `sqrt` correctly, and Rust does not fuse or reassociate them without
an explicit `mul_add` or fast-math flag. That also holds when the compiler vectorises a loop, so the SIMD build for
WebGPU keeps the rules' bits. Types that pick their own SIMD code do not promise this. `glam`'s `Vec3A`, `Vec4`, `Quat`
and `Mat4` can round differently between SIMD and scalar builds, so use them for presentation and keep them out of
rules. The `det` module and the lints cover the operations where that is not
enough.

`hash` is the state comparison primitive. `Hasher64` is FNV-1a over 64-bit words. Two worlds with the same hash are
expected to have the same state; a test that steps a scenario twice, or steps it natively and as WASM, compares
hashes per tick. The same mechanism drives replays, the parity tools and the network codec's checks.

## Prediction

A game that wants client-side prediction implements a second trait:

```rust,ignore
pub trait Predicted: Rules {
    /// Exact state of one predicted seat.
    type Checkpoint: crate::wire::Delta + crate::wire::Wire;
    /// Context built from the replicated view: proxies and dynamic walls.
    type Context;

    fn capture(&self, seat: Seat, out: &mut Self::Checkpoint);
    fn restore(
        &mut self,
        seat: Seat,
        tick: Tick,
        checkpoint: &Self::Checkpoint,
        cx: &Self::Context,
    );
    /// Distance in metres between the seat's positions in two checkpoints.
    fn position_error(a: &Self::Checkpoint, b: &Self::Checkpoint) -> f32;
    /// True when a correction must snap.
    fn discontinuity(a: &Self::Checkpoint, b: &Self::Checkpoint) -> bool;
}
```

`Predictor<R: Predicted>` owns the predicted world, a ring of the inputs it predicted with and a ring of
checkpoints. `predict` steps one tick and emits presentation events. `reconcile` compares a server checkpoint with
the predicted checkpoint at the same tick:

- If the bits match, nothing happens.
- Otherwise the predictor restores the checkpoint, rebuilds the context from the snapshot, and replays the stored
  inputs up to the present tick, within a fixed bound on pending ticks, without emitting presentation events.
- It reports the position error, how many ticks it replayed and whether the correction must snap.

The client draws the predicted seat at its predicted position plus a render offset. A small correction decays over
a short blend; a large one, or a discontinuity such as death, clears the offset. Only position is corrected this
way; facing and animation follow the predicted state.

What goes in a checkpoint is the game's decision. The type must encode exactly enough state for `restore` to
reproduce the predicted seat, and it must derive `Delta` and `Wire` so it can travel on the wire. The engine does
not inspect its fields.

### Presenting the local seat's hits at once

Authoritative events normally play on the render clock, which runs a round trip plus the interpolation delay behind
the present. A hit by the local player then shows well after the press. Key the events you predict instead. The
client presents the predicted hit at once. When the server's copy arrives it is delivered on arrival and marked as
a confirmation, so the game applies its numbers without playing the effect twice.

```rust,ignore
impl PredictReplication<World> for Replicator {
    // ... checkpoint, input_acks, position, context ...

    // A predicted rules event and the replicated event that confirms it
    // share a key, here (target id, cast sequence).
    fn predicted_key(event: &Event, seat: Seat) -> Option<u64> {
        match event {
            Event::Hit { by, target, cast } if *by == seat => Some(hit_key(*target, *cast)),
            _ => None,
        }
    }
    fn receipt_key(event: &WireEvent, seat: Seat) -> Option<u64> {
        match event {
            WireEvent::Hit { by, target, cast, .. } if *by == seat => Some(hit_key(*target, *cast)),
            _ => None,
        }
    }
}

// Each frame, after ClientSession::frame:
for due in session.predicted_events() {
    play_hit_effects(&due.event); // the press lands now
}
for due in session.events() {
    match due.source {
        EventSource::Confirmed => apply_numbers(&due.event), // effects already played
        _ => {
            play_hit_effects_for(&due.event);
            apply_numbers(&due.event);
        }
    }
}
for missed in session.mispredicted() {
    retract_hit(missed.key); // never confirmed: the server disagreed
}
```

A prediction that no authoritative event confirms is reported once by `mispredicted()` after the newest snapshot
has passed its tick by `SessionConfig::prediction_timeout` ticks (60 by default). A zero timeout waits
for the snapshot to reach the predicted tick. The session tracks at most
`PREDICTION_CAPACITY` (64) unconfirmed keys and forgets them on `rejoin`. A keyed event with no pending
prediction arrives as a `Receipt`, also on arrival.

The rules can also forgive an early press. `amper_core::ability::PressBuffer` remembers a press for a few ticks
and fires it on the first tick the action is ready, so a press made just before a cooldown ends is not lost:

```rust,ignore
if input.attack {
    self.attack_buffer.press(self.tick);
}
let ready = self.cooldown.ready <= self.tick;
if self.attack_buffer.fire(self.tick, ready, 6) {
    self.start_attack();
}
```

Keep the buffer in the predicted checkpoint so prediction fires it on the same tick as the server.

Remote units trail the present by the interpolation delay. A game that sends snapshots every tick can lower the
delay's floor from four ticks to one more than the observed snapshot interval:

```rust,ignore
let config = SessionConfig::new(protocol, wire).with_delay_floor(DelayFloor::SnapshotInterval);
```

Run `amper netsim latency` to compare press-to-visible latency and remote-unit delay on simulated links.

## The wire format

`amper_core::wire` holds a bit-packed format and two traits:

- `Wire` writes a full record. It is used for control messages, keyframes and journals.
- `Delta` writes the difference against a baseline. A struct becomes a change mask with one bit per field, then
  the changed fields in declaration order. A nested struct is one bit in its parent's mask and carries its own
  mask, which is how a view gets a cheap hierarchical mask.

`#[derive(Wire)]`, `#[derive(Delta)]` and `#[derive(DeltaEnum)]` come from `amper_derive`. Field attributes choose
the encoding: `bits = n`, `var(a, b, c)` with an absolute fallback, `pos(x)` for quantised positions, `tick`, `xor`
for exact floats, `list` for bounded arrays, `str(max_bytes)` for bounded strings, `spawn` for fields written only
when an entity appears, and `skip` for fields that stay local. A writer writes into a caller-owned slice and can
mark and rewind, so an encoder can try a record and take it back. A reader checks every count against a fixed
capacity and never allocates.

The codec compares integers and bits. Quantisation happens once, in the game's replicator, so a decoded view equals
the server's stored view exactly. That equality is the property the codec tests.

## The network layer

For a quicker first view, call `server_match.set_first_step_keyframe(true)`
before attaching seats. This sends the first view on the next step, even
between scheduled snapshots. Leave it disabled to preserve the usual cadence.

`amper_net` connects a `Rules` world to a transport. A game implements `Replicate` to describe what one recipient
should see, and `PredictReplication` for the client half that maps a view back into a checkpoint and context.

**Transport.** The server listens for WebTransport over HTTP/3, with a WebSocket fallback on the same port. A
native client speaks both; a browser uses `web-transport-wasm` or the page's `WebSocket`. Both sides are polled,
never awaited, from the thread that owns the game. IO runs on a separate task or thread and meets the poller
through bounded queues. `amper_net::transport::MemServer` provides an in-process transport for practice and tests.
Keep advancing its clock after a server close so clients can receive any delayed frames and the close reason.

For a longer headless check, run
`AMPER_NET_SOAK=1 cargo test -p amper_net --lib soak_ -- --test-threads=1 --nocapture`.
It simulates an hour at 60 Hz and then 3,000 joins and departures on one seat.
After warming up, each test checks that allocations and frees balance in count and bytes on its thread.

To repeat connections on native loopback, run
`AMPER_NET_EXTRA_BATCHES=248 cargo test -p amper_net --features server,client-native --lib native_server_polling_does_not_allocate_or_free_on_loopback`.
Each of the two initial batches and every extra batch joins and closes two WebTransport and two WebSocket clients.

When a sender reaches a control budget, later control frames wait behind that frame, even across a
long gap between polls. A normal close follows the queued frames.

**Channels.** Snapshots and inputs travel as datagrams. Small reliable messages and large keyframes travel on
streams. A datagram stays under the session's `max_datagram_size` and under 1,100 bytes; the codec never fragments
a datagram.

**Snapshots.** The server keeps a ring of recent quantised views per client. Every input datagram acknowledges the
newest snapshot the client holds. The server encodes the next snapshot against the newest acknowledged view, or
sends a keyframe when there is no usable baseline. Resetting the baseline history drops
the old entity values and keeps the storage for the next snapshots. When a player or spectator
leaves, the server releases their history, pending events and cues. The final connection counters
remain available until the slot is reused.

An entity gets a per-connection slot when it enters view, so an
unchanged entity costs nothing and a changed one costs its slot, a mask and the changed fields.

**Match completion.** When `Replicate::ended` returns true, players receive the final view on the keyframe
stream and pending reliable events on the control stream, even between scheduled snapshots. After calling
`ServerMatch::finish` directly, advance at least one more step to queue these frames. Keep polling and
advancing while clients acknowledge the final view. A replacement connection gets the final state with
fresh event sequences. A final frame that cannot be sent is tried again; the player stays attached. The match still
needs the players' datagrams after the end: they carry the acknowledgement and no longer reach the world. Store the outcome in the replicated view so it survives a reconnect.

**Overflow.** A priority accumulator scores entities by type, distance and staleness and defers updates that do not
fit. When the oldest reliable event no longer fits in a snapshot, it travels on the control stream
so later events can follow. Nothing is dropped except cues that are explicitly droppable, and those are counted.

If an input packet fills up, the client sends the newest held input and the oldest commands that fit.
The rest keep their sequence numbers for later packets. A single command that cannot fit with the
held input and a full tick is rejected before prediction and counted in `ClientCounters::command_full`.

**Timing.** The client keeps a slewed estimate of the server clock, sends inputs at the server tick plus half the
round trip plus a jitter reserve, and buffers remote units slightly behind the present so interpolation has
something to interpolate between. Extrapolation is bounded and then holds. If a replacement keyframe
arrives ahead of the render clock, the client keeps the last displayed view until the new one is due. The server buffers a tick or two of
input, repeats the last input if one is missing, and marks the substitution so the client can classify the
correction.

**Server and client.** `server::ServerMatch` owns one match and its seats; `server::ServerLoop` owns a set of
matches sharing a clock and a transport. `client::ClientSession` owns clock sync, the input lead, prediction and
the interpolation buffer. In a client, `amper_client::net::MatchLink` wraps a `ClientSession`, a transport and an
optional in-process authority. Call `MatchLink::simulate` from `Game::simulate`, then `MatchLink::present` and
`MatchLink::after_anim` with a presenter.

**Joining.** A match does not choose who plays, but it does choose which seat each connection owns:
`server::SeatHost` answers a join with a free seat, and `client::Join` runs the other half of that exchange over
the control stream. `MatchLink::join` drives both for a windowed client in one call; the example uses it.

Features decide which IO is compiled. The codec and the pure-logic match loop build with no features. A server
enables `server`, a native client `client-native`, a browser `client-web`. The client crate's `net` feature pulls
the integration together.

### Measuring a join

Call `client::JoinTiming::start()` just before connecting. Pass clones to
`Join::with_timing` and `ClientSession::track_join` before their first polls.
For a connection opened before lobby traffic, call `transport_opened()` as soon as it opens.
Call `match_started()` on the local start signal and `assets_loaded()` when the
required resources are usable, even during the lobby. Call `frame_drawn()`
after the first match draw. This logs once in debug builds. Read `report()`
at any time, including on failure. Use a new handle after rejoin.

### Keeping a join visible

During a match dial, call `Join::poll_progress(remaining)` once per frame.
Show the Connecting task using its Display text. On Seat build the session
and send Ready, converting any error with `Failure::from`. During a
scheduled retry use `JoinProgress::retrying(remaining)` until the next dial.

Keep calling `ClientSession::frame` while loading. Follow it with
`session.join_progress(waiting_for_host, assets, drawn, remaining)`.
Pass `JoinAssets::Loading { done, total }` from the required asset set,
then Ready or Failed. Show “Loading 2 of 5” for known totals and the task
alone for unknown totals. Keep the overlay until InMatch. Give each wait a
countdown from your clock, or pass `Duration::MAX` for an open-ended lobby.
On Error keep the reason visible and stop driving that attempt.

If the connection closes in the same poll as Welcome, the close reason wins.
A blocking `Join::wait` returns `JoinError::Protocol` if the buffer fills
before Welcome, even with an unlimited wait.

When both players are ready, forward join progress to `Flow::observe`. Keep the assigned seat in the session.

## The networked example: `net_game`

`crates/amper_client/examples/net_game/` is a complete small match over the real transport. One binary is both a
headless dedicated server and a windowed client: each player is a coloured cube on a ground plane, moved with
**WASD** or the arrow keys. `rules.rs` is the deterministic game, shared by the server and both clients; `main.rs`
holds the server, the client and the self-test.

It needs the `net-server` feature, which turns on `net` too, and takes a mode:

```sh
cargo run -p amper_client --features net-server --example net_game -- server
cargo run -p amper_client --features net-server --example net_game -- client
cargo run -p amper_client --features net-server --example net_game -- client
```

Run the server in one terminal, then the client command in two more. Both modes take an address as the next
argument (`-- server 0.0.0.0:5000`, `-- client 192.0.2.20:5000`); the default is `127.0.0.1:4433`.

### The rules

The example's whole state is one position per seat, in fixed point:

```rust,ignore
#[derive(Clone, Copy, Default, Delta, Wire)]
pub struct Checkpoint {
    #[delta(var(4, 8, 12), abs = 16)]
    x: i16,
    #[delta(var(4, 8, 12), abs = 16)]
    z: i16,
}
```

`World::step` advances each seat by its held direction, in integers:

```rust,ignore
player.x = (player.x + i16::from(input.x) * SPEED / 127).clamp(-LIMIT, LIMIT);
player.z = (player.z + i16::from(input.z) * SPEED / 127).clamp(-LIMIT, LIMIT);
```

The input (`Held { x: i8, z: i8 }`) is a direction, not a velocity or a position. A seat's position depends on
nothing but its own input, so replaying the same inputs from a checkpoint gives exactly the server's bits.
`Rules::hash` mixes the tick and every checkpoint; `Predicted::capture` copies one seat's checkpoint and `restore`
writes the tick and checkpoint back.

### Server mode

The server binds QUIC with a development certificate and a control policy:

```rust,ignore
let policy = ControlPolicy::without_chat(JOIN.join);
let transport =
    QuicServer::bind(ServerConfig::new(bind, CertificateConfig::dev(), policy))?;
```

`JOIN` is the handshake both ends name: one version byte and the kinds for `Join`, `Welcome` and `Ready`:

```rust,ignore
const JOIN: JoinProtocol = JoinProtocol::new(1, 1, 2, 3);
```

`ControlPolicy::without_chat(JOIN.join)` admits a connection on its first control frame when its kind is `Join`.
It names kind 255 as the chat kind, which no engine control frame uses, so no kind pays the 5-in-10-s chat limit
and every kind shares the 20-per-second budget. A game with chat calls `ControlPolicy::new(JOIN.join, chat_kind)`
instead.

`ServerMatch` owns the match; the example aliases it as `Authority`:

```rust,ignore
let world = Authority::new(
    World::new(&(), 1),
    Replicator,
    config.protocol.generation,
    SEATS,
    Duration::ZERO,
);
```

`SeatHost` answers the joins, created with the same protocol and the seat count:

```rust,ignore
seats: SeatHost::new(JOIN, SEATS),
```

`Server::pump` polls the transport, answers the handshake and steps the match at 60 Hz. `SeatHost::is_join` and
`is_ready` classify the control frames, `join` holds the lowest free seat and queues its `Welcome`, and `ready`
releases that seat for `ServerMatch::attach`. The replies are queued rather than written from the callback,
because `ServerMatch::poll` borrows the transport; `flush` sends them after the poll has returned:

```rust,ignore
world.poll(transport, now, |authority, conn, event| match event {
    ServerEvent::Opened { peer } => println!("net_game: {peer} connected"),
    ServerEvent::Frame(Channel::Control, frame) if seats.is_join(frame) => {
        if let Some(seat) = seats.join(authority, conn) {
            println!("net_game: {conn:?} offered seat {seat}");
        }
    }
    ServerEvent::Frame(Channel::Control, frame) if seats.is_ready(frame) => {
        let Some(seat) = seats.ready(conn) else {
            return;
        };
        // The client's session is polling now: the match owns the seat from this
        // tick, and the keyframe it sends first is kept by the client's handover.
        match authority.attach(conn, seat, config, now) {
            Ok(previous) => {
                seats.replaced(previous);
                println!("net_game: seat {seat} joined ({conn:?})");
            }
            Err(error) => {
                println!("net_game: {conn:?} could not take seat {seat}: {error:?}");
            }
        }
    }
    ServerEvent::Closed(_) => match seats.forget(conn) {
        Some(seat) => println!("net_game: seat {seat} left ({conn:?})"),
        None => println!("net_game: {conn:?} closed before joining"),
    },
    _ => {}
});
// Replies go out after the poll: `world.poll` borrows the transport for its callbacks.
for (conn, error) in seats.flush(transport) {
    println!("net_game: could not answer {conn:?}: {error}");
}
```

`Closed` calls `forget`, which frees the seat and drops any reply still queued for that connection. When `attach`
replaces a connection, `replaced` queues a close for the old one with code 4. `Server::wait` sleeps until the next
tick is due, clamped to a few milliseconds so transport IO is polled often. The match starts at the server's first
tick, so a client that joins late receives a keyframe at whatever tick the match has reached.

### Client mode

`client` opens a window through `app::run`, and `NetGame::new` finishes the join before the frame loop starts.
One call dials, joins and finishes the handshake; the session builder runs with the seat the server assigned:

```rust,ignore
let config = ConnectConfig::new(authority).with_dev_certificate(CERT_HASH_TIMEOUT)?;
// The server names the seat in `Welcome`, so the session is built from it there.
let link = Link::join(
    &config,
    RemoteTransport::Auto,
    JOIN,
    &[],
    JOIN_TIMEOUT,
    rules::session,
)?;
```

`Link` is `MatchLink`. `MatchLink::join` connects with `RemoteTransport::Auto` (WebTransport, with a WebSocket
fallback), sends `Join` with the body after its version and kind bytes (empty here), and blocks up to
`JOIN_TIMEOUT` for `Welcome`. It sends `Ready`, then builds the link by calling the session builder with the seat
the server assigned, because prediction is per seat; the example's builder is `rules::session`:

```rust,ignore
pub fn session(seat: Seat) -> ClientSession<World, Replicator, OTHERS, 0> {
    ClientSession::new(
        session_config(),
        Some((World::new(&(), 1), seat, SEATS)),
        bounds(),
    )
}
```

The builder runs last: its input is the seat the server assigned and its output is the whole client session. Any
message the server sent between `Join` and `Ready`, the first keyframe included, is replayed on the session's
first frame, so the handover loses nothing.

`with_dev_certificate` is the trust story for a development server. `CertificateConfig::dev()` mints a self-signed
leaf and publishes its SHA-256 at `/cert-hash` over plain HTTP on the same authority; the call reads that route
and pins the hash in `ConnectConfig::cert_hash`. A deployed server leaves the pin unset and relies on the CA
store.

A shipped game should dial a name, so a server can move without a new build. If players may still need its old
address, call `transport::set_fallback_host("play.example.com", "192.0.2.7")` once at startup. A native client then
dials the second host when the first cannot be resolved or does not answer. An IPv4 address works on an IPv6-only
phone network too, if the network has a NAT64 gateway.

The one-call join blocks, so it is native-only. A browser drives `Join::poll` from its own frame loop, and a game
that reads more than the seat out of its welcome drives `Join` and passes the connection to `MatchLink::connect`.

### What is predicted

`MatchLink::simulate` is called from `Game::simulate`, the only place the frame loop meets the network:

```rust,ignore
let axis = cx.input.state().axis(self.movement);
self.link.simulate(cx, &mut |_| Sample {
    held: Held {
        x: (axis.x * 127.0).round() as i8,
        z: (axis.y * 127.0).round() as i8,
    },
    // This game has no presses or requests, so those streams stay empty.
    press: None,
    request: None,
});
```

For each tick the client is about to run, the link samples the keys, sends the direction to the server and steps
its own copy at once. The cube moves on the frame the key is pressed, not a round trip later. The server's snapshot
carries the exact state of that seat in `Fixed::local`. The session compares it with what it predicted; if they
differ it restores the server's state and replays the inputs the server has not answered yet. In this game the
replay lands exactly, because the seat depends on nothing else.

`present` draws the local seat from the predictor's two most recent checkpoints, blended by the input fraction.
When a stall exhausts the prediction window, the blend holds the latest
checkpoint until prediction resumes.

```rust,ignore
let position =
    local.prev.position() * (1.0 - local.frac) + local.curr.position() * local.frac;
```

That keeps the cube smooth on a frame that stepped no tick.

### What is replicated

`Replicator::fill` builds one snapshot for one recipient. Every client receives its own seat as fixed state, and
every other seat as a unit to draw:

```rust,ignore
out.fixed = Fixed {
    local: Some(world.players[usize::from(recipient.seat)]),
};
// Every other seat as a unit the client draws. The network id is the seat plus
// one: id 0 means "no entity" on the wire.
for (seat, player) in world.players.iter().enumerate() {
    if seat != usize::from(recipient.seat) {
        out.units.push(Player {
            id: seat as NetId + 1,
            x: player.x,
            z: player.z,
        });
    }
}
```

A `Player` is the remote half of the game: position plus a network id. The id is the seat plus one, because id 0
means "no entity" on the wire. `Player::motion` converts the fixed-point position to metres for interpolation. The
client draws remote units a few ticks behind the newest snapshot, between the two samples around its render tick,
which is what makes the other cube look smooth at 60 Hz.

### The self-test

`--selftest` runs the whole path with no window: a real server and two real clients in one process, the clients on
threads, over the real transport on loopback. The server binds port 0 so the operating system picks a free port:

```rust,ignore
let mut server = Server::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
```

Each client joins with `Join` directly, because it has no `MatchLink` and no frame loop:

```rust,ignore
let mut join = Join::new(transport::connect(&config), JOIN);
let seat = join.wait(JOIN_TIMEOUT)?;
let mut session = rules::session(seat);
// `ready` answers the seat and hands over everything that arrived before the session
// existed; the first keyframe is waiting in there.
let mut transport = join.ready()?;
```

That is the exchange `MatchLink::join` runs, split so the session can be stepped by hand. Each client holds a
different direction for 1.5 s, lets go, and waits 0.4 s for the interpolation to settle. The test then asserts
that each client's predicted seat is within 0.5 m of the server's position, that its remote seat is within 1.0 m,
and that both cubes moved from their spawn points. The clients drive `ClientSession::frame` directly, which is the
same call `MatchLink::simulate` makes for a window, minus the shell.

```sh
cargo run -p amper_client --features net-server --example net_game -- --selftest
```

### Joining, from both ends

`amper_net` carries a match, not a lobby. It does not run matchmaking, keep a server list or interpret room
codes: who plays together and what a join means is the game's. The seat exchange itself is engine code, in both
directions.

**Client side.** `client::Join` owns the client half. `Join::new(transport, protocol)` starts it on a transport
that is already dialling, `Join::connect(config, protocol)` dials first, and `with_body` appends the game's join
bytes after the version and kind bytes, such as a room code or a defs digest. `poll` moves the handshake one step
and returns a `JoinState`: `Connecting`, `Waiting`, `Seat(seat)` or `Closed(close)`. `wait` is the native blocking
form of that loop. Pass `Duration::MAX` to wait without a deadline. Once a seat is known the game builds its
session and calls `ready`, which sends
`Ready` and returns the connection for `ClientSession::frame` or `MatchLink::connect`.

The handshake consumes no message except `Welcome`: reliable frames are held, datagrams keep the newest 64, and
each is delivered to the session with the age it was read at. On the other side, `SeatHost` holds the seat until
`Ready`, so the match sends no keyframe before the client's session exists and is polling. Between those two
rules, the keyframe the server sends on attach cannot be lost.

`amper_client::net::MatchLink::join` wraps the client half for a windowed match: dial, `Join`, `Welcome`, `Ready`,
and build the session from the seat, all in one call. `MatchLink::dial` is the shorter form for a game that
already knows its seat: it skips the handshake and takes a finished session. The self-test uses `Join` directly
because it drives the session by hand rather than through a frame loop.

**Host side.** `server::SeatHost` owns the host half. Create it with the `JoinProtocol` and the number of seats,
guard each control frame with `is_join` and `is_ready`, answer with `join` and `ready`, pass what `attach`
returned to `replaced`, call `forget` for every close and `flush` after `ServerMatch::poll` has returned. `join`
offers the lowest seat that is neither attached nor held, so two joins in flight never receive the same seat.
`free_seat` is that query on its own, and `ServerMatch::free_seat` is the match's raw free-seat query, without
the seats `SeatHost` is holding between `Join` and `Ready`. `admit` holds a seat the game picked itself, for a
lobby, a party or a rejoin, and refuses the connection when the seat is taken.

**What stays the game's.** A welcome longer than the three bytes `SeatHost` writes: a game whose `Welcome` carries
defs, field widths or a resume token answers joins for its own layout, using `ServerMatch::free_seat` and
`SeatHost::admit` for the assignment. A frame loop that must not block, such as a browser: it drives `Join::poll`
instead of `MatchLink::join`. And a seat settled some other way: that game dials with `MatchLink::dial` and skips
the handshake.

## Playing with a party

Create `amper_net::flow::Flow::default()`. Send Guest or SignIn followed by Accepted
with the party snapshot, including a solo member for someone playing alone.
Implement Social in the game or account binding. Pass confirmed updates to PartyChanged
and display take_notice() for leadership changes. No account credentials enter the flow.

Send Queue or a Lobby snapshot from Hub. Advance Elapsed with real frame deltas.
Send Check with the server time remaining and forward Accept or Decline to the service.
Once admitted, use BeginLoad with all match participants. Feed the loader's bytes or
completed steps to Progress and mark each participant Loaded when usable. MatchEnded
keeps the party together. MatchRunning offers Reconnect for a still-active match.

For fallback only, parse a typed code with Code::parse and send Join from Hub.
Flow::with_invite(Code::invite()) consumes an explicit --join=K7M2 or ?join=K7M2
on admission. Keep RoomClipboard open on desktop (feature room-clipboard). Call
browser::copy or browser::paste during a user gesture on a secure page with client-web.
Keep manual entry available. Codes locate lobbies and confer no permissions.
