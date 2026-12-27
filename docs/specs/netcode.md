# Amper netcode spec

See also [Amper architecture](../architecture.md).

## 0. Decisions at a glance

| Area | Decision |
| --- | --- |
| Transport | WebTransport over HTTP/3 (`web-transport-quinn` natively, `web-transport-wasm` in the browser, `web-transport-trait` as the shared session API). WebSocket over TLS on the same port number as the fallback, same framing. One `Transport` trait on the client, one `ServerTransport` on the server. |
| Channels | Datagrams: snapshots (30 Hz) and inputs (60 Hz). Reliable streams: one client-opened control stream for application messages and one server-opened stream per keyframe. Events and cues ride inside snapshot datagrams. |
| Wire | Bit-packed, LSB-first. Datagrams ≤ min(1,100 B, the session's `max_datagram_size`). |
| Codec | `#[derive(Delta)]` over integer views and exact f32 fields. Snapshots delta-code against the newest acknowledged of the last 32 sent views. |
| Overflow | A priority accumulator defers changed entities to later snapshots and lists them as deferred. Nothing is dropped except droppable cues, which are counted. |
| Checkpoint | XOR-delta coding preserves exact f32 bits. |
| Keyframes | Only when no acknowledged baseline exists (join, rejoin, a stall over 1 s). Sent on a stream; snapshot datagrams pause until it is acknowledged. |
| Timing | One slewed server-clock estimate (±2 %, hard resync above 250 ms). Input clock = server clock + half RTT + an adaptive reserve, closed-loop on the server's reported input margin (target 1-2 ticks). Remote units drawn 4 ticks (66.7 ms) plus a jitter allowance behind; extrapolation ≤ 100 ms, then hold. |
| Inputs | 60 Hz datagrams carry the last 6 ticks. Repeat the last held input for up to 6 missing ticks, flagging each, then go neutral. |
| Prediction | `amper_core::Predictor` restores the checkpoint and replays up to 60 pending ticks. |
| Server | A tokio IO thread and a sim thread stepping matches at 60 Hz communicate over wait-free SPSC rings. The sim thread allocates nothing in steady state. |

## 1. Crates and where things live

| Crate / module | Owns | Builds for |
| --- | --- | --- |
| `amper_core::wire` (new) | `BitWriter`, `BitReader`, the `Wire` and `Delta` traits, var classes, f32 XOR coding, schema fingerprints | native, wasm32 |
| `amper_derive` (new proc-macro crate) | `#[derive(Wire)]`, `#[derive(Delta)]` | host |
| `amper_core::rules` | `Rules`, `Predicted` (extended in 6.2) | native, wasm32 |
| `amper_core::predictor` (new) | `Predictor<R: Predicted>`: input ring, prediction history, restore, replay, error and counters | native, wasm32 |
| `amper_net` (new) | `transport` (feature-gated IO), datagram headers, `Frame` and `Slots`, baseline ring, acks, priority accumulator, event ring, server match loop and connection table, client session (clock, input lead, interpolation buffer) | core: native and wasm32; `server`, `client-native`, `client-web` features add IO |
| `amper_tools::netsim` (new) | the deterministic network simulator and its reports | native |

`Wire` and `Delta` live in `amper_core` so rules crates can derive them without the net layer. `amper_net` owns
baselines, slots, acks and priority. A separate replicator implements `Replicate` and owns scratch state.
`amper_client`'s `Presenter` takes the replicator's view types. The `cargo metadata` gate checks dependencies.

## 2. Transport

### Join progress and failures

The optional `client::JoinProgress` follows the online flow's Connecting,
Loading, InMatch and Error states. The room service owns Joining and Lobby.
Match transport admission has its own Seat handoff. The two layers can run
on independent clocks. No progress call schedules retries or changes timeouts.

| State | What to show |
| --- | --- |
| Connecting | Transport (including automatic fallback), Compatibility when a preface was sent, or Welcome while awaiting a seat |
| Connecting with Retrying | Seconds until the game's next attempt, rounded up. Zero returns to Transport |
| Seat | Build the assigned session and send Ready |
| Loading | Assets with done and optional total, WaitingForHost, FirstSnapshot, then FirstFrame |
| InMatch | The required assets are ready, a snapshot was accepted, the host gate cleared and a frame was drawn |
| Error | Keep the reason visible until the user retries or leaves |

A deadline of zero ends a pending wait with Timeout. A received close wins
even alongside Welcome. A full handshake buffer before Welcome reports
HandshakeFull because no more frames can be read. A full buffer with a seat
still hands off normally. Existing poll and wait behaviour stays unchanged.

| Failure | Detail available to the UI |
| --- | --- |
| Closed | 0 normal, 1 refused, 2 protocol, 3 send overflow, 4 replaced, 5 shutdown, 6 idle, 7 receive overflow, 8 incompatible, 65535 link lost. Preserve custom codes |
| Dial | Last failure if no protocol opened. DNS, refused, timed out, untrusted certificate, validity, hash mismatch, certificate rejected, unavailable, browser handshake, invalid authority or other. ConnectReport retains both attempts |
| Handshake | Malformed Welcome, premature Ready or send error (closed, full, too large, invalid channel) |
| HandshakeFull | Reliable buffer filled before a seat arrived |
| Timeout | The game's current wait budget expired |
| Assets | A required asset failed. Keep the loader's original diagnostic for logs |

Both layers use the same Failure. Use Failure::advice for the message and action.
The network layer emits no new wire codes.

### 2.1 Endpoints and sessions

- **One port number, two protocols.** The server listens on UDP and TCP with the same number: 4433 in development and typically 443 for production. UDP carries QUIC (HTTP/3, WebTransport at path `/match`). TCP carries HTTPS with a
  WebSocket upgrade at `/match/ws`, and in dev the certificate hash at `/cert-hash` (2.4).
- **Crates.** Server and native client: `web-transport-quinn` 0.14 over `quinn` 0.11 with `rustls` 0.23; `tokio`.
  Browser: `web-transport-wasm` (WebTransport through `web-sys`). Both expose the `web-transport-trait` 0.5
  `Session` (`send_datagram`, `recv_datagram`, `max_datagram_size`, `open_bi`, `accept_uni`, `close`). WebSocket:
  `tokio-tungstenite` on the server and the native client, `web_sys::WebSocket` in the browser. Versions are pinned
  to what spike 1 validates; 0.14.0 and 0.5.3 are in the lock today.
- **QUIC settings.** Congestion control `LowLatency` (BBR). Idle timeout 10 s, keep-alive 2 s. 0-RTT off (the Join
  carries a resume token; replayable early data is not allowed, per `transport-security.md`). Datagram receive
  buffer 64 datagrams.
- **WebSocket liveness.** The server pings each WebSocket every 2 s and closes one it has heard nothing from for
  10 s, so a half-open WSS connection ends as a QUIC one does. Browsers and the native client answer pings unasked.
- **One session per match connection.** Inside it:

| Channel | Direction | Use |
| --- | --- | --- |
| Datagrams | both | Snapshots S→C, inputs C→S |
| Control stream | bidirectional, opened by the client first thing | `Join` → `Welcome` or `Refusal`, then all small reliable messages (3.5) |
| Keyframe streams | unidirectional, one per keyframe, opened by the server | One `Keyframe` each, then finished. A separate stream per keyframe keeps a big keyframe from holding up control messages behind a loss. |

- **Connect order (client).** WebTransport to `https://host:port/match`. If the browser has no `WebTransport`, or
  the session is not ready within 2.5 s, open `wss://host:port/match/ws`. Remember the choice for that server for
  10 minutes. Native clients use the same order, and wait up to 5 s for a server that took up the QUIC handshake
  within the 2.5 s. Then open the control stream and send `Join`.
- **Handshake limit (server).** 4 s from the first packet to an open session (`ServerConfig::handshake_timeout`), which
  leaves room to send one lost early packet again. Past it the server closes the QUIC connection with 0x10d, and the
  native client reports `DialFailure::TimedOut` at once.

### 2.2 The `Transport` traits (`amper_net::transport`)

Both sides are polled, never awaited, from the thread that owns the game: the client's frame loop, the server's sim
thread. IO runs elsewhere (a tokio thread natively, `spawn_local` tasks in the browser) and meets the poller through
bounded queues (8.2). Which transport is underneath is visible only through `kind()` and stats.

```rust
pub enum TransportKind { WebTransport, WebSocket, Memory }
pub enum Channel { Control, Keyframe }
pub enum Received<'a> { Datagram(&'a [u8]), Frame(Channel, &'a [u8]), Closed(Close) }
pub struct Close { pub code: u16, pub reason: CloseReason }   // codes in 3.5
pub struct TransportStats {
    pub kind: TransportKind, pub rtt: Option<Duration>,         // transport RTT where the platform exposes it
    pub bytes_sent: u64, pub bytes_received: u64,
    pub datagrams_sent: u64, pub datagrams_received: u64,
    pub datagrams_dropped_local: u64,                            // our queue was full
    pub max_datagram: u16,
}

/// Client end of one match connection.
pub trait Transport {
    fn kind(&self) -> TransportKind;
    fn is_open(&self) -> bool;
    fn max_datagram(&self) -> usize;                                 // min(1,100, session limit)
    fn send_datagram(&mut self, payload: &[u8]) -> Result<(), SendError>;   // never blocks; Full = dropped
    fn send_frame(&mut self, channel: Channel, payload: &[u8]) -> Result<(), SendError>;
    fn poll(&mut self, sink: &mut dyn FnMut(Received<'_>));          // drains what has arrived
    fn stats(&self) -> TransportStats;
    fn close(&mut self, code: u16, reason: &str);
}
pub fn connect(config: &ConnectConfig) -> Box<dyn Transport>;      // WebTransport, then the WebSocket fallback

/// Server end: every connection on the process.
pub trait ServerTransport {
    fn poll(&mut self, sink: &mut dyn FnMut(ConnId, ServerEvent<'_>)); // Opened { peer }, Datagram, Frame, Closed
    fn send_datagram(&mut self, conn: ConnId, payload: &[u8]) -> Result<(), SendError>;
    fn send_frame(&mut self, conn: ConnId, channel: Channel, payload: &[u8]) -> Result<(), SendError>;
    fn close(&mut self, conn: ConnId, code: u16, reason: &str);
    fn stats(&self, conn: ConnId) -> TransportStats;
}
```

Implementations: `WtClient` (native quinn), `WtWebClient` (wasm), `WsClient` (native), `WsWebClient` (wasm),
`QuicServer` (WebTransport and WebSocket listeners behind one `ServerTransport`), and `MemTransport` (an
in-process pair used by tests and by the network simulator, 10.1). Time never enters this trait: callers pass `now`
to everything that needs a clock, so the simulator can drive the same code on virtual time.

### 2.3 WebSocket fallback

- Each WebSocket binary message is one frame: `u8 channel` (0 datagram, 1 control, 2 keyframe) then the payload,
  byte for byte what WebTransport would carry. `TCP_NODELAY` on both ends.
- TCP is reliable and ordered, so "datagrams" arrive late instead of never. To keep stale snapshots from queueing,
  the server skips a snapshot for a WebSocket connection whose unsent bytes exceed 8 KiB; the skipped snapshot
  consumes no sequence number. The client does the same for inputs above 4 KiB unsent. Everything above the
  transport (acks, baselines, input redundancy) works unchanged.
- Expect worse feel under loss: a lost TCP segment holds every later snapshot for a retransmit. That is why it is
  the fallback, not the default (arch 3).

### 2.4 Certificates

| | Dev and LAN | Production |
| --- | --- | --- |
| Certificate | ECDSA P-256 leaf minted at startup, self-signed or signed by a local dev CA. Valid for 13 days starting one hour before minting. SANs include `localhost`, loopback, the bound IP, and any configured host and LAN IPs. | ACME (Let's Encrypt) per host name, one certificate shared by QUIC and TCP. `rustls-acme` with TLS-ALPN-01 on TCP 443, or certbot with HTTP-01 when 443 is taken (then the server loads the PEM files). Renew at 30 days left. The server compares the modification time and length of both PEM files every 30 s and loads a changed pair through a `ResolvesServerCert`: new handshakes on both listeners get the renewed certificate within 30 s and open sessions keep their keys. A pair that does not parse or match keeps the old identity and is tried again at the next check, so a renewal hook replaces each file with a rename. `QuicServer::reload_pem` loads at once and returns the error. |
| Browser trust | WebTransport accepts `?certHash=` on the dev page, using the current leaf hash from the server's startup output or `/cert-hash`. WSS uses the browser's certificate store. | System roots. |
| Native trust | Set `ConnectConfig::cert_hash` from a trusted dev server. WebTransport and WSS both pin the leaf and check its validity dates. Native WSS also checks its name. WebTransport and the pinned downloads do not: the pin already says which certificate it is. | Leave `cert_hash` unset and use system CA verification. |
| Rotation | Regenerated at every start and when 12 days old; the old hash keeps working for open sessions | ACME renewal; the PEM files are picked up within 30 s (above), with no restart |

For browser WSS, mint a local root once with `CertificateConfig::generate_dev_ca()`.
Save its certificate and private key as separate PEM files and keep the key private.
Import the certificate as a trusted root in the browser or OS certificate store.
Pass `CertificateConfig::dev_ca("dev-ca.pem", "dev-ca-key.pem")` and the application’s `ControlPolicy` to `ServerConfig::new`
for localhost, or use `CertificateConfig::DevCa` to specify a hostname or LAN IPs.
Connect using a name or IP listed in the leaf's SANs. Both listeners share the
rotating leaf, and `/cert-hash` publishes its current hash for pinned clients.
The same trusted root covers new leaves after restarts and rotation. A server
configured through `--cert` and `--key` can also serve a leaf issued by a trusted
local CA (for example, one set up with mkcert). These PEM deployments use CA
trust and omit the dev hash endpoint.

### 2.5 Limits and abuse

| Limit | Value | Over the limit |
| --- | --- | --- |
| Datagram payload | ≤ min(1,100, `max_datagram_size`) | The encoder never exceeds it (4.5). A received datagram over 1,100 B is dropped. |
| Stream frame | `varint` length prefix, ≤ 16 KiB (keyframe), ≤ 4 KiB (every other kind) | Close with code 2 (protocol error) |
| Inbound datagrams | 200 per second per connection | Excess dropped and counted |
| Malformed datagrams | 50 per second | Each one dropped and counted; above the limit, close with code 2 |
| Control frames C→S | 20 per second shared, or a kind's own `ControlPolicy::kind_budgets` entry; chat 5 per 10 s | Excess is held back, not dropped: the server stops reading the connection's control frames until the window has room (on WSS that also holds its datagrams). Excess chat answers a `ChatRefused` |
| Server send queues | 64 datagrams, 64 KiB of control frames per connection | Datagrams: drop newest and count. Control: close with code 3. |
| First control frame | An admitted kind within 5 s of the session opening (`join_kind` by default) | Close, no reply |

A client reads its `Welcome` through `transport::Handshake`: it shows each control frame to the caller and holds
keyframes, datagrams and the control frames the caller leaves, each with its arrival age, then `finish()` hands the
same transport to the session, which receives the held messages first. Held reliable frames are never dropped; at
256 KiB the handshake stops reading and reports `HandshakeEnd::Full`. It keeps the newest 64 datagrams.

`ServerConfig::control.additional_first_kinds` adds application-defined kind bytes to `join_kind` for both
WebTransport and WSS. The transport checks the kind byte and forwards the full frame to `ServerTransport::poll`,
including version mismatches, so the application can send the refusal envelope (§3.5). Any admitted first kind
takes a connection slot and is subject to the same frame limits.

## 3. Wire format

### 3.1 Primitives

- **Bit stream.** Values are written low bit first into a little-endian bit stream: bit `i` of the stream is bit
  `i % 8` of byte `i / 8`. A message ends at the next byte boundary; pad bits must be zero and nothing may follow,
  or the decoder rejects it.
- **Var classes.** `var(a, b, c; abs n)`: a 2-bit selector, then `a`, `b` or `c` payload bits (selector 0, 1, 2),
  or the absolute value in `n` bits (selector 3). Signed deltas are zigzag coded (`(d << 1) ^ (d >> 31)`). The
  encoder picks the smallest class that fits.
- **Exact f32 (`xor`).** `x = cur.to_bits() ^ base.to_bits()`, never zero because the field changed. Write
  `lz = x.leading_zeros()` in 5 bits, then the `31 - lz` bits below the leading one (the leading one is implied).
  Decoding is exact for every bit pattern, including -0.0 and subnormals.
- **Net ids.** Entities are named by their rules id (`u32`, unique within a match), coded `var(12, 16, 24; abs 32)`
  unsigned.
- **Ticks.** `Tick = u32`, written as a zigzag delta against the baseline's value, `var(4, 8, 12; abs 24)`. Ticks
  that move with the clock ("last walked 1 tick ago") are stored in the view as ages, so they stay unchanged.
- **Angles.** `u16` in `bits` steps of a full turn, computed with `amper_core::det::atan2` on the server so bytes are
  reproducible.

### 3.2 Datagram headers

**Snapshot (server to client).** About 8 bytes.

| Bits | Field | Notes |
| ---: | --- | --- |
| 8 | `version` | Game protocol version |
| 3 | `kind` | 0 snapshot, 1 input |
| 5 | `flags` | bit 0 `E` echo present, 1 `F` match finished, 2 `W` waiting to start, 3 `B` seat is bot-driven (do not predict), 4 reserved |
| 8 | `generation` | Low byte of the 32-bit match generation (process-unique, full value in `Welcome`); datagrams from another generation are dropped |
| 16 | `seq` | Snapshot sequence for this connection, wrapping |
| 5 | `base` | `seq - baseline_seq`, 1-31. Never 0 in a datagram (4.7). |
| var | `tick` | `tick - baseline.tick`, `var(4, 8, 12; abs 24)` unsigned |
| 6 | `margin` | Server input margin in ticks, signed, clamped to -32..31 (5.3) |
| 4 | `substituted` | Bit `i` set: the server repeated or neutralised this seat's input at tick `tick - 1 - i` (5.5) |
| 24 | `echo` | Only with `E`: the client's 16-bit millisecond stamp from its newest input datagram, then 8 bits of milliseconds the server held it |

**Input (client to server).** About 14 bytes.

| Bits | Field | Notes |
| ---: | --- | --- |
| 8 | `version` | |
| 3 + 5 | `kind`, `flags` | bit 0 `E`: echo requested (the client sets it on 4 datagrams per second); bit 1 `N`: no input was sampled for `tick`, the held window is a one-entry placeholder that the server ignores and counts (an acknowledgement pulse before the first input or for a waiting or bot-driven seat, and the transport keepalive) |
| 8 | `generation` | |
| 16 | `seq` | Client datagram sequence |
| 16 | `ack` | Newest snapshot or keyframe sequence the client has decoded |
| 32 | `ack_bits` | Bit `i`: `ack - 1 - i` decoded too |
| 24 | `tick` | Newest input tick in this datagram |
| 3 | `count - 1` | Ticks in the window, 1-8 (normally 6) |
| 16 | `stamp` | Only with `E`: client clock in ms, wrapping |

Snapshots carry no ack bits for inputs: inputs are redundant, and what the server did with them comes back as
`margin` and `substituted`.

### 3.3 Snapshot body

After the header, in this order. Section 4 defines each encoding.

| # | Section | Encoding | Typical cost |
| --- | --- | --- | --- |
| 1 | `fixed` | `Delta` of the game's fixed part against the baseline | Depends on the view |
| 2 | Reliable events | 1 bit "any"; if set, `u16` first event sequence, count minus one in 6 bits, then the events (4.6) | 1 bit when quiet |
| 3 | Unit records | 8-bit count, then records (4.3) | 0 B per unchanged unit |
| 4 | Unit deferred | 1 bit "any"; if set, count minus one in 7 bits and that many 7-bit slots | 1 bit |
| 5 | Effect records | as 3 | |
| 6 | Effect deferred | as 4 | |
| 7 | Cues | 6-bit count, then droppable events (4.6) | |

### 3.4 Input body

Encode the latest held input against the default, then each older input against the next newer one. Newest-first
ordering lets the server stop at ticks it has. The game defines its input fields.

### 3.5 Stream messages

Every frame is `varint length`, then the body. The body's first byte is the protocol version (0 for the refusal
envelope), the second its kind; the rest is bit-packed by `#[derive(Wire)]`, except the refusal envelope, which is
byte-aligned. Kinds are numbered per direction.

Games define control messages. `Keyframe` carries a `u16` sequence, `u24` tick and snapshot body encoded against
the empty view, without events or cues, on its own uni stream. `EventOverflow` carries events beyond ring capacity.

Close codes: 0 normal, 1 refused, 2 protocol error, 3 send queue overflow, 4 replaced by a newer session for the
same seat, 5 server shutting down, 6 idle. The transport closes with code 1 and sends no application payload when
every connection permit is held at `Join` or when a full pending pool gives a connection's slot to another source
(2.5). Code 3 means only that a reliable queue overflowed.

### 3.6 Versioning

The derives emit `const SCHEMA: u64` per type, hashing field names, types, attributes and order. Games can
combine type fingerprints into a schema value and check it during the handshake.

## 4. The delta codec

### 4.1 Traits (`amper_core::wire`)

```rust
pub trait Wire: Sized {                       // full encoding: control messages, journals, keyframes
    const SCHEMA: u64;
    fn write(&self, w: &mut BitWriter, cx: &WireCx) -> Result<(), Full>;
    fn read(r: &mut BitReader, cx: &WireCx) -> Result<Self, Bad>;
}
pub trait Delta: Clone + Default {
    const SCHEMA: u64;
    /// Exact equality: integers by value, f32 by bits.
    fn same(&self, base: &Self) -> bool;
    /// Called by a parent only when !same(base). Structs may also be called when equal (they write a zero mask).
    fn write_change(&self, base: &Self, w: &mut BitWriter, cx: &WireCx) -> Result<(), Full>;
    fn read_change(base: &Self, r: &mut BitReader, cx: &WireCx) -> Result<Self, Bad>;
}
pub struct WireCx { pub id_bits: u8, pub pos_bits: [u8; 2] }  // from Welcome; same on both sides
```

`BitWriter` writes into a caller-owned `&mut [u8]`, reports `bits()`, and supports `mark()` / `rewind(mark)` so an
encoder can try a record and take it back. `BitReader` never reads past its slice; every count it reads is checked
against a fixed capacity before use, so garbage cannot drive a loop. Neither allocates.

Views hold quantised integers (and exact f32 only where restore must be bit-exact). Quantisation happens once, in
the game's `Replicate` code; the codec only compares and codes integers and bits, so a decoded view equals the
server's stored view exactly. That equality is the codec's core test.

### 4.2 `#[derive(Delta)]` semantics

A struct is coded as a change mask with one bit per field (declaration order, low bit first), then each changed
field's `write_change` in the same order. A nested struct field is one bit in its parent's mask and carries its own
mask: grouping fields into nested structs is how a view gets a cheap hierarchical mask (one group bit when nothing
in the group changed).

| Field type and attribute | Changed means | Written when changed |
| --- | --- | --- |
| `bool` | value differs | nothing: the mask bit says it flipped |
| `uN`/`iN`, `#[delta(bits = n)]` | value differs | the absolute value in `n` bits |
| `uN`/`iN`, `#[delta(var(a, b, c), abs = n)]` | value differs | zigzag delta from the baseline, `var(a, b, c; abs n)`; class 3 carries the absolute value |
| `u16` position, `#[delta(pos(x))]` or `pos(y)` | value differs | `var(6, 10, 13; abs pos_bits)` delta |
| `u16` angle, `#[delta(bits = n)]` | value differs | absolute (cheaper than a delta at ≤ 10 bits) |
| `Tick`, `#[delta(tick)]` | value differs | 3.1 tick coding |
| `f32`, `#[delta(xor)]` | bits differ | 3.1 XOR coding |
| `Vec2` of `f32`, `#[delta(xor)]` | either component's bits differ | 2-bit component mask, then the changed components |
| `Id` | value differs | `id_bits` absolute |
| `NetId` | value differs | 3.1 net id coding |
| fieldless enum (`#[derive(DeltaEnum)]`) | value differs | `ceil(log2(variants))` bits |
| `Option<T>` | presence or inner value differs | 1 bit "present"; if present, `T::write_change` against the baseline's inner value if it had one, else against `T::default()` |
| `[T; N]` | any element differs | N-bit element mask, then changed elements against the baseline's element |
| `ArrayVec<T, N>`, `#[delta(list)]` | length or any element differs | new length in `ceil(log2(N + 1))` bits, then a mask over the elements that existed in both (changed ones against the baseline's element), then the new elements against `T::default()` |
| nested `struct: Delta` | any field differs | its own mask and fields |
| `#[delta(spawn)]` on an entity field (`net_id`, `def`, `team`) | never coded in updates | written only in spawn records (4.3) |
| `#[delta(skip)]` | | never on the wire (server-side bookkeeping) |

`#[derive(Wire)]` uses the same attributes and writes every field in its absolute form (deltas against
`Default`). Lists keep the rules' deterministic order (sorted or insertion-ordered), so a list delta stays small;
an unordered list would show as churn in the bandwidth report.

### 4.3 Entity tables and slots

The view is a `Frame<F, U, X>` (`amper_net::frame`): a fixed part `F: Delta` and two entity tables, `Slots<U, NU>` for
units and `Slots<X, NX>` for effects. The game chooses the types and capacities.

```rust
pub trait Entity: Delta {
    fn net_id(&self) -> NetId;
    /// Base priority of this entity for this recipient (4.5).
    fn priority(&self, focus: QPos) -> f32;
}
```

- **Slot assignment is per connection and lives in `amper_net`.** The game hands over its entities as a list sorted by
  `NetId`; the session keeps each net id in the slot it had and gives new ones the lowest free slot. A freed slot is
  not reused until the client has acknowledged a snapshot in which it was empty, so an older baseline can never
  confuse two entities. The final view of a match cannot wait for that. In it a new entity takes the slot of one that
  left, because the view goes out as a keyframe and the client drops its older baselines for it.
- **Records.** Each record is `slot` (7 bits), `op` (2 bits), payload:

| `op` | Meaning | Payload |
| --- | --- | --- |
| 0 update | Entity in this slot changed against the baseline | `U::write_change(cur, base)` |
| 1 spawn | Slot was empty in the baseline, or held another net id | `#[delta(spawn)]` fields, then `U::write_change(cur, U::default())` |
| 2 despawn | Entity left the view | 2-bit reason: 0 removed, 1 hidden (interest), 2 out of range |
| 3 | reserved | |

- **Unchanged entities cost nothing.** A slot with no record is either unchanged since the baseline or listed in
  the deferred section; the client copies the baseline entity in both cases and marks deferred ones stale for
  interpolation (5.6).

### 4.4 Baseline ring and acknowledgements

- **Server, per connection:** a ring of the last 32 views it sent, indexed by `seq & 31`, each stored as the view
  the client will hold after decoding it (4.5 step 7), plus per entry the tick, the highest reliable event sequence
  it carried, and whether it is acknowledged.
- **Client:** a ring of the last 32 decoded views, same indexing.
- **Acks.** Every input datagram carries `ack` (the newest sequence decoded) and 32 `ack_bits`. A client acks a
  sequence only after decoding it, which required its baseline, so an acknowledged view is always one the client
  holds. Acks arrive 60 times a second; losing one costs nothing.
- **Baseline choice.** The newest acknowledged sequence within 31 of the next sequence. If there is none, the next
  message is a keyframe (4.7).
- **Wrap.** Sequences compare by signed 16-bit difference. A snapshot whose baseline slot in the client's ring
  holds another sequence is undecodable and dropped (it cannot happen unless the server breaks the 31 rule).
- **Duplicates and reordering.** A sequence already decoded is ignored. A late snapshot is still decoded if its
  baseline is held, stored, acknowledged and used for interpolation if it fills a gap.

### 4.5 Building one snapshot

Per connection, on a snapshot tick (every second tick):

1. Pick the baseline (4.4). Budget `B = transport.max_datagram()` bytes.
2. Write the header.
3. Write `fixed` against the baseline. The checkpoint is never deferred. If `header + fixed` exceeds `B - 200`,
   send a keyframe and increment `checkpoint_overflow`.
4. Write unacknowledged reliable events, oldest first, until 256 B are used; the rest wait (4.6).
5. Collect candidates: every slot whose entity differs from the baseline (updates, spawns, despawns) in either table,
   and every droppable cue for this recipient. Score each:
   - entity: `acc[slot] + priority` where `priority = entity.priority(focus)`, plus 4 for a spawn and 6 for a
     despawn;
   - cue: its own priority.
6. Sort candidates by score, descending, ties by table then slot. Encode each into its section's scratch buffer
   (units, effects, cues) if it fits the remaining budget after reserving the section counts and 7 bits for every
   entity deferred so far; otherwise defer it (entities) or drop it (cues, counted as `cues_dropped`). Stop trying
   after 8 consecutive misses and defer or drop the rest. Assemble the sections in the 3.3 order.
7. Store the view the client will hold: the baseline, with every encoded record applied and every deferred entity
   left as it was in the baseline. Storing the server's current entity for a deferred slot would corrupt every later
   delta against this sequence. In debug builds and in netsim, decode the datagram against the stored baseline and
   assert it equals the stored view.
8. Accumulators: an encoded entity resets to 0, a deferred one adds its priority, an unchanged one resets to 0.
   Because a deferred entity's score grows each snapshot, it is sent within a few snapshots however busy the match
   is. **Nothing is dropped** except cues.


### 4.6 The acknowledged event ring and cues

`Replicate::events` hands each recipient's events to `amper_net` in two classes:

- **Reliable.** Appended to the connection's ring of 64 with a 16-bit event sequence. Every snapshot carries every
  unacknowledged event (up to 256 B a snapshot, oldest first). When the client acks a snapshot, everything it
  carried is acknowledged. The client applies an event once, by sequence. If the ring is full, the oldest pending
  events move to an `EventOverflow` control message: a reliable event is never lost, only delayed. Events are coded
  with net ids, never slots, because they may be resent after a slot is reused.
- **Droppable (cues).** Sent once, in the next snapshot, by priority (4.5 step 6). A lost or dropped cue is gone;
  only presentation depends on cues.

Events carry their tick as an age from the snapshot tick, so a resent event keeps its original tick and the client
presents it on the right frame. Schedule remote events against the interpolation clock and apply receipts for
local actions on arrival. Keyed events for the local seat (6.6) are also delivered on arrival.

### 4.7 Keyframes

With `ServerMatch::set_first_step_keyframe(true)`, a newly attached or replaced
seat gets a keyframe on its first simulation step. This skips up to three ticks
of cadence delay at interval four. The match still has to start. Subsequent
snapshots follow the generation phase, and pending keyframe and spectator
rules stay unchanged. Default off. Hosts should budget for an extra snapshot
build on an otherwise quiet tick.


A keyframe is a snapshot body encoded against the empty view (every entity a spawn, the checkpoint against
`default()`), sent as a `Keyframe` message on a new server-opened stream. It is used only when the connection has
no acknowledged baseline: on join, on rejoin, and when acks stop for longer than the ring (about 1 s). While a
keyframe is unacknowledged, the server sends no snapshot datagrams to that connection (inputs still flow); the first
datagram after the ack is a delta against it. An unacknowledged keyframe is replaced after 2 s. The cap is 16 KiB.

So snapshot datagrams are always deltas against an acknowledged view, there is one encoder with two budgets, and a
datagram is never fragmented.

### 4.8 Exact checkpoints

Derive `Delta` on the game's checkpoint and use `#[delta(xor)]` for exact f32 and `Vec2` fields.

## 5. Timing

### Join observations

Opt in with one client-side `JoinTiming` per dial. All `JoinReport` fields are elapsed
from connect start (zero) on one monotonic clock. Open is the first open poll.
Handshake and Ready sends measure enqueue. With compatibility required on both
ends, Welcome is the first evidence of compatibility and room admission, so they
share a timestamp. No separate compatibility round trip occurs. The first accepted
snapshot includes a keyframe. Match start, first-frame assets and draw are game
signals and can overlap. Unobserved events remain absent even after a close.

### 5.1 Clocks

All times are the client's monotonic clock `t` in seconds; ticks are server ticks (60 Hz). The client keeps one
estimate and derives three clocks from it.

| Clock | Definition | Drives |
| --- | --- | --- |
| Server clock `C(t)` | Slewed estimate of the server's current tick | Everything below |
| Input clock `I(t) = C(t) + lead` | The tick the client's next input is for | Input sampling and prediction |
| Render clock `R(t) = C(t) - owd - D` | `owd` = smoothed RTT / 2; `D` = interpolation delay | Remote units, effects, events |

### 5.2 Clock sync

- **Samples.** Each snapshot gives a transit sample `s = a × 60 - tick` (`a` = arrival time). The client keeps 2 s of
  samples and uses the fastest, `s_min`: it has the least queueing.
- **RTT.** The `E` echo: RTT = now - stamp - held. Four echoes a second; smoothed with gain 1/8, jitter as the
  smoothed absolute difference of successive samples. Where the transport reports an
  RTT, the client uses the smaller of the two.
- **Target.** `S(t) = t × 60 - s_min + owd × 60`.
- **Slew.** `C` advances at `60 × pace` ticks per second with `pace = 1 + clamp(0.1 × e, -0.02, +0.02)`, where
  `e = S(t) - C(t)` in ticks. If `|e|` exceeds 15 ticks (250 ms), `C := S` at once and the input and render clocks
  re-anchor (count `clock_resyncs`).
- **Passed target.** A snapshot whose tick has reached the prediction target `floor(I) + 1` proves `C` stale: the
  server stepped that tick before sending it, so the client lost time against the server (a hitch, a suspended tab,
  a headless client stepping fixed 1/60 s under load) by more than its lead and less than 15 ticks. The predictor
  restored to that snapshot would have no tick left to step, and so sample and send no input, while 2 % slew took
  seconds. Instead `C := max(C, S, tick)` and `I := max(I, C + lead)` in the same frame (count `clock_resyncs`), and
  stored echo phases move by as much. The jump is forward only and lands on the estimate the clock was slewing to,
  so late, reordered and duplicated snapshots cannot trigger it: only a tick from past the target can. `R` keeps
  slewing at its 4 % limit, so remote units do not jump. Independently of the clock, prediction always steps through
  the newest snapshot's tick, so a frame that receives a snapshot samples and sends at least that tick's input.
- **Join.** `C` starts at the keyframe's tick plus `owd`; the slew limit applies from the first snapshot.

### 5.3 Input lead and the server's margin

- `lead = owd × 60 + reserve` ticks. `reserve` starts at `2 + 2 × jitter_ticks` and stays within [1, 12] ticks.
- **Feedback.** Each snapshot reports `margin`: the minimum over the ticks stepped since the previous snapshot of
  `newest input tick held for this seat - tick being stepped`, and `substituted` (5.5). The client steers the margin
  into 1-2 ticks:
  - any `substituted` bit: `reserve += 1`, at most once per 100 ms;
  - `margin ≥ 3` for a whole second: `reserve -= 0.25` per second;
  - otherwise hold.
- **Applying a lead change.** `I(t)` moves toward `C(t) + lead` at most 2 % faster or slower than `C`. When the
  target is more than 2 ticks ahead (a latency spike), the client may run one extra prediction tick per frame
  (never more than 2 ticks in a frame). Lead never drops by a step.
- **Cap.** The client predicts at most 60 ticks beyond the newest checkpoint; past that it stops producing ticks
  until a snapshot arrives.

### 5.4 Inputs on the wire

- One input datagram per predicted tick, sent right after the tick is predicted; when a frame produces two ticks,
  one datagram carries both.
- **Redundancy.** The window is the last 6 ticks; 4 when the last 10 s showed no snapshot loss and no substituted
  ticks.
- Predict with the same decoded input the server applies.

### 5.5 The server's input buffer

- Per seat, a ring of 64 ticks of received held state. Inputs for ticks already stepped, or 60 or more ticks ahead,
  are discarded.
- **Stepping tick T:** if T's input is present, use it. Otherwise repeat the last applied held state (presses and
  requests stripped) for up to 6 consecutive ticks (100 ms), then neutral (no movement or buttons, aim kept), and
  set T's bit in `substituted`. The input lead targets a margin of 1-2 ticks, so this buffer holds 1-2 ticks and
  adds no delay of its own.
- Before a seat's first input, or while its owner is disconnected, the seat follows 8.3.

### 5.6 Interpolation and extrapolation

- **Delay.** `D = floor + spread + min(2, spread / 2)` ticks, capped at 30 (500 ms), where `spread` is the 2 s range of
  transit samples. `floor` is 4 by default. A session opts into `DelayFloor::SnapshotInterval`
  (`SessionConfig::with_delay_floor`) to use `max(2, interval + 1)` instead, where `interval` is the smallest tick
  gap between the last 16 newer snapshots (loss widens a gap, never the minimum). It stays 4 until two snapshots
  have arrived. At 60 Hz snapshots the floor is 2 ticks, at 30 Hz 3. `D` starts at 4 and shrinks to the lower
  target at the usual rate. `D` grows at once and shrinks at 0.25 ticks per second (faster when it exceeds the target by more
  than two snapshot intervals). `R` follows its target at a pace within [0.96, 1.04], braking to 0.90 when the
   buffer is about to run dry. A delay change plays as a slight pace adjustment.
- **Sampling.** Each decoded view is complete, so the client interpolates each entity between the two decoded views
  around `R(t)`: positions linearly, angles along the short arc, everything discrete from the older view.
- **Stale entities.** An entity deferred in the newer view has no sample there; the client treats it as missing at
  that tick and interpolates or extrapolates from its last known samples. An entity deferred
  in all of the client's views is held where it was last shown, also if those views build on one from before its
  spawn. One that is not shown waits for a fresh sample.
- **Extrapolation.** Past the newest sample: units continue linearly from their last two samples for at most 6 ticks
   (100 ms), then hold. The game can use additional motion fields to extrapolate and clamp to world bounds.
- **Lower floor.** With the interval floor and 60 Hz snapshots, `m2-gate` runs without holds and `bad` holds no
  more often than with the default floor. `amper netsim latency` reports the remote delay and holds for both.

## 6. Prediction and reconcile

### 6.1 Predict mode

The client steps a prediction world supplied by the game using `amper_core::Predictor` on native and wasm32.
The game supplies the checkpoint and replay context, such as collision proxies from the snapshot. Include the
state of each RNG stream the predicted step reads.

### 6.2 `Predicted` and `Predictor` (`amper_core`)

```rust
pub trait Predicted: Rules {
    /// Exact state of one predicted seat plus what predict mode needs around it.
    type Checkpoint: Delta + Wire;
    /// Context built from the replicated view: proxies, dynamic walls.
    type Context;
    fn capture(&self, seat: Seat, out: &mut Self::Checkpoint);
    fn restore(&mut self, seat: Seat, tick: Tick, checkpoint: &Self::Checkpoint, cx: &Self::Context);
    /// Distance in metres between the seat's positions in two checkpoints (smoothing, counters).
    fn position_error(a: &Self::Checkpoint, b: &Self::Checkpoint) -> f32;
    /// True when a correction must snap, never smooth (alive changed).
    fn discontinuity(a: &Self::Checkpoint, b: &Self::Checkpoint) -> bool;
    fn correction_policy(&self) -> &dyn CorrectionPolicy { &DefaultCorrectionPolicy }
}
```

`Predictor<R>` holds the predicted world, a ring of the inputs it predicted with (by tick, 128), and a ring of the
checkpoint captured after each predicted tick (64). Its API: `predict(tick, input, events)` steps one tick and emits
presentation events; `reconcile(tick, checkpoint, context, cause_hints) -> Reconciled` runs 6.3; `render_offset()`
and `advance_presentation(dt)` run 6.4; `counters()` returns the values in 6.5.

A game can override `Predicted::correction_policy` to return its own
`amper_core::predictor::CorrectionPolicy`. Override any of `classify`, `game_cause`,
`snap_distance` or `blend_seconds`. The defaults classify errors over 5 cm
as external (including forced motion), substituted, contact or unexplained,
in that order. Returning `None` from `classify` skips cause assignment and
per-cause counting. The independent `game_cause` hook can attach a static
label to the same errors, even with counting disabled. Read it on
`Reconciled::game_cause`. `snap_distance` sets the threshold in metres or returns
`None` to disable distance-based snaps. Checkpoint discontinuities always snap.
`blend_seconds` sets the duration when a correction grows the render offset.
Section 6.4 describes the default presentation settings.

### 6.3 Reconcile

On each newly decoded snapshot with tick `k` and checkpoint `C`:
1. If `k` is not newer than the last reconciled tick, stop.
2. If `history[k]` is bit-equal to `C` and the relevant prediction context is unchanged, drop history before `k` and stop.
3. Otherwise remember the predicted present position `p_old`, `restore(seat, k, C, context)`, and replay the stored
   inputs for ticks `k ..= I - 1` without emitting presentation events. At 100 ms RTT, about 10 ticks are pending,
   with a maximum of 60 (5.3).
4. `error = p_old - p_new` at the same present tick. Classify it using the correction counters, then smooth or snap (6.4).
5. Inputs before `k` that the server substituted are already in `C`: nothing to replay, but the `substituted` bits
   tell the counters the cause.

### 6.4 Smoothing and snapping

- Draw the local entity at its predicted position plus `render_offset`. Add the correction `error` to the offset.
- Decay the offset linearly over 125 ms, or 200 ms when the correction exceeds 1 m with a contact hint
  or during forced motion. Restart the timer if the offset grows.
- **Snap** (offset cleared, no blend) when `|error| > 1 m`, or `> 2 m` with a contact hint, or when
  `discontinuity` is true. During forced motion, blend unless `discontinuity` is true.
- Facing and animation follow the predicted state; only position carries an offset.

### 6.5 Counters

Per client, logged every 10 s and in the match summary:

| Counter | Definition |
| --- | --- |
| `corrections_5cm` | Reconciles whose `|error| > 0.05 m`, by cause |
| Cause `substituted` | The server substituted an input for a tick in the replay window |
| Cause `external` | State changed through an interaction outside the predicted state |
| Cause `contact` | The game set the contact hint using its own collision rule |
| Cause `unexplained` | The default classifier found no matching hint. |
| `snaps`, `replay_ticks` (mean, max), `checkpoint_matches` (share of snapshots that hit step 2) | |
| `clock_resyncs`, `reserve` (mean), `margin` histogram | |
| `interp_holds` (an entity held past extrapolation), `stale_samples` | |

### 6.6 Keyed predicted events

`Predictor::predict` returns a tick's events the first time it predicts the tick, never on replay, and the session
lists them in `predicted_events()` as `EventSource::Predicted`. A game presents a local action's result from them
at once, before the server has stepped it. Two `PredictReplication` hooks, both `None` by default, pair a
prediction with its authoritative copy:

```rust
fn predicted_key(event: &R::Event, seat: Seat) -> Option<u64> { None }
fn receipt_key(event: &Self::Event, seat: Seat) -> Option<u64> { None }
```

- **Prediction.** A predicted event with a key joins a ring of pending predictions (`PREDICTION_CAPACITY` = 64,
  no heap). A key already pending keeps its first entry. A full ring evicts the oldest (`predictions_evicted`).
- **Confirmation.** An arriving reliable event or cue with a receipt key for the local seat is delivered on arrival,
  not on the render clock: `EventSource::Confirmed` if it removes a pending prediction with that key
  (`predictions_confirmed`), otherwise `EventSource::Receipt`. The game applies a confirmation's authoritative
  numbers and skips the effects it already played. Events without a receipt key keep `is_receipt` and 4.6.
- **Expiry.** After each frame's polling and prediction, a pending prediction whose tick the newest snapshot has
  passed by `SessionConfig::prediction_timeout` ticks (60, one second, by default) moves to `mispredicted()` for
  that frame (`predictions_mispredicted`) so the game can retract it. Measuring against snapshot ticks rather than
  time means a stalled link reports nothing until snapshots resume.
- **Reset.** `rejoin` clears the ring without reporting. A seat that loses its checkpoint keeps its pending
  predictions; their copies can still arrive.

On `m2-gate` (100 ms RTT) and `bad` (200 ms) the keyed path shows the local seat's hits on the press frame. The
authoritative copy is delivered 80-130 ms sooner than on the render clock: the interpolation delay plus one-way
latency it no longer waits for (10.1, `amper netsim latency`).

## 8. The server

### 8.1 Threads

| Thread | Runs | Never does |
| --- | --- | --- |
| IO | A tokio `current_thread` runtime: the QUIC endpoint, the TCP listener (WebSocket upgrade, dev `/cert-hash`), one task per session for datagrams and streams, certificate reloads | Touch a match |
| Sim | Every match on the process, stepped at 60 Hz | Await, lock, allocate in steady state, call the OS except to sleep |
| Writer | Journals, match summaries, net stats | Block the sim thread (it drains an SPSC ring) |

One process per vCPU. Matches are owned by the sim thread from creation to retirement.

### 8.2 Queues

- Per connection: an inbound `rtrb` SPSC ring of 256 fixed 1,104-byte datagram slots (IO → sim), an outbound ring
  of 64 (sim → IO), and a byte ring of 64 KiB each way for control frames (length-prefixed). Connection events
  (opened, closed) arrive on one bounded MPSC `crossbeam` `ArrayQueue`.
- After a step, the sim thread wakes each connection's send task once (`tokio::sync::Notify::notify_one`, lock-free
  on the fast path). The IO side turns slots into `Bytes` for quinn; that allocation is on the IO thread, not the
  sim thread.
- Full inbound ring: drop the datagram and count. Full outbound ring: drop the snapshot (the client acks what it
  gets) and count. Full outbound control ring, or a full inbound one on the server: close the connection with
  code 3. A client drops an inbound keyframe that would take keyframes past half of its 64 KiB receive budget, so a
  game that stops polling still has room for control frames; the server resends its keyframe until one is
  acknowledged.
- A client whose game has stopped polling does not close when its 64 KiB of control frames fill. WebTransport and
  the native clients stop reading the control stream, so the server is held back by flow control: it can send
  about a window more (1.25 MiB to a native QUIC client) and queue 64 KiB itself before its send queue overflows
  and it closes with code 3. A stalled native WebSocket client answers no ping, so it sends a pong unasked every
  2 s. A browser WebSocket cannot stop reading: it holds frames up to `UNPOLLED_FRAME_CAP` (4 MiB;
  `Transport::set_unpolled_frame_cap`) and past it closes with code 7. That cap is a byte bound of its own and does
  not follow the keepalive limit.

### 8.3 The sim loop

```
next = now
loop:
    sleep until next                       # no spinning on a shared vCPU
    if now - next > 1 s: next = now; log stall
    drain connection events; drain each connection's inbound ring into its match's seat buffers
    for each match due:                    # catch up at most 4 steps per wake, count deferred steps
        apply presses and requests; pick inputs (5.5); step; collect events
        if tick is a snapshot tick: begin team frames, fill and encode each recipient, push to outbound rings
        push applied inputs and summary samples to the writer ring
    wake send tasks
    next += 1/60 s
```

- Matches with odd generation numbers snapshot on odd ticks, even on even, to halve the encode peak.
- Tick work p50/p99, deadline misses, deferred steps and per-match encode time are logged every 10 s.
- **No allocation in steady state.** Everything is sized at match creation: the world, seat input rings, per-client
  baseline rings with fixed-capacity tables, `ArrayVec` lists, the events `Vec` (capacity 256, cleared per tick),
  encode scratch (one 1,104-byte buffer per section), candidate arrays (256). A counting global allocator in netsim
  and a server test assert zero sim-thread allocations over 10,000 ticks.
- **Disconnects.** No datagram for 3 s releases the seat's input to neutral.
  session closes after 5 s of silence or the QUIC idle timeout. Both limits are the match's `Timeouts`, which a
  host may change. The match closes the connection itself and the host hears it from `drain_closed`, with the
  cause; the game hears a seat's loss in `Replicate::detached`, whoever closed it.
- **The host's view of a step.** A match is `created` and runs no clock until `start(now)`, so a host that gates
  matches passes one raw clock to every call. Between steps the host may change the world (`world_mut`) to queue
  commands the next step applies. After each step the journal record is made from the world (`set_journal`), and a
  delayed spectator replica is handed the same view (`SpectatorReplica::follow`). When the match ends
  (`finish`, or `Replicate::ended`) the world and seat inputs stop. Every connection receives the final
  view on the keyframe stream and outstanding reliable events on the control stream. This happens on
  the ending step for `Replicate::ended` and the next scheduled step for an explicit `finish`. A
  spectator gets it on its first snapshot tick on which its source shows the last tick of the match. A complete
  final datagram can arrive first with the same sequence. Tail steps retry an unacknowledged or failed
  final frame without dropping the player,
  and serve any newly admitted connection the final view with a fresh event sequence. The schedule tick
  keeps counting and spectator sources are still served, so a delayed replica plays out its tail. `next_snapshot_tick` is the snapshot phase.
- **The end reaches every client.** A keyframe has no flags. If the game set `finished`, tail steps therefore repeat
  the flags once the client has acknowledged the final view: eight 8-byte datagrams, at least 100 ms apart (133 ms for
  a spectator with four ticks between snapshots), with the sequence of that view. There are none if the final view is
  larger than a keyframe can be. The first datagram with `finished` whose view a client already holds as its newest
  gives it the flags of that view. An older client counts a duplicate and ignores it. Once a client knows that the match
  finished, that stays until a rejoin, and its predicted world goes back to the final checkpoint.
- **A finish right after a snapshot.** An explicit `finish` can follow a snapshot of the same tick. The final keyframe
  then has that snapshot's sequence and tick. The client takes it if its view differs from the snapshot it holds. If it
  holds a keyframe with that sequence, it takes only one with more entities, because the two can arrive in either order.
  An acknowledgement can be for either view, so the server sends a keyframe that differs at least four times, at the
  resend interval.
- **Stalled frames are not silence.** The client session leaves its transport a keepalive (`set_keepalive`): an
  input packet with the newest ack, one neutral held input at a tick the server has already stepped, no presses
  or requests. The transport sends it once the game has sent no datagram for 250 ms and every 250 ms after, so a
  hidden browser tab or a native window in a modal loop keeps its seat. The server sees no new inputs: it repeats
  the last held input for 6 ticks and then goes neutral, as for any gap, and with the ack stalled it falls back to
  keyframes after 1 s. The native client sends from its IO thread. The browser client, on WebTransport and on WSS,
  checks the keepalive on three things: a message that a dedicated worker posts the page every 250 ms, the page's
  own 250 ms timer, and every arrival. A hidden tab throttles the page's timer to about once a second, and Chrome
  to once a minute for a page with a WebSocket hidden over 5 minutes; it throttles neither the worker's timer nor
  arrivals. The worker is what keeps a hidden seat through a stall in the server's traffic: with the timer alone, a
  WSS page hidden over 5 minutes was silent for as long as the stall, past the 5 s close (#118). The check sends by
  the time since the last datagram, so the three together send no more than one does. The worker's script is
  inline (a blob URL, revoked once the worker has it), and the worker ends with the connection. Where a page cannot
  start one (no `Worker`, a `worker-src` policy that leaves out `blob:`), the transport runs on the timer and the
  arrivals as before, with that timer's throttling. A transport that wraps another must forward `set_keepalive`.
- **The keepalive has a time limit.** A client transport stops sending the keepalive once the game has not polled
  it for `KEEPALIVE_LIMIT` (120 s; `Transport::set_keepalive_limit` changes it). It measures that on its own clock
  (the native IO thread; the browser's worker ticks, timer and arrival callbacks), because the frame loop is what stalled. Past the
  limit the client is silent, so the server releases the seat's input 3 s later and closes it with code 6 at 5 s,
  as for a peer that is gone. A poll before the close starts the keepalive again. A wrapping transport must forward
  `set_keepalive_limit` too, and `set_keepalive_interval` (the keepalive's silence and repeat time, 250 ms unless
  set; a lobby connection can use seconds). A stalled client can still be closed earlier: its unpolled control
  frames are bounded as 8.2 describes, with code 3 from the server once its send queue backs up, or code 7 from a
  browser WebSocket at its cap.

### 8.4 Hosting and replay

The host manages admission, room codes and reconnect. A new session can resume a reserved seat and receive a
keyframe. It replaces the old session with close code 4. A host can attach a journal to record applied inputs.

## 10. Test plan

### 10.1 The network simulator (`amper_tools::netsim`)

- **Deterministic.** A virtual clock in microseconds, an event queue ordered by (time, sequence), and impairments
  drawn from `amper_core::Rng` streams. The real server loop and N real
  client sessions run in one process over `MemTransport`, all on virtual time. Same seed, same bytes: a test hashes
  every datagram of a 60 s run twice.
- **Impairments, per direction:** base latency; jitter (uniform, normal, or bursts); loss (Bernoulli and
  Gilbert-Elliott bursts); reordering (a datagram held back by a random extra delay); duplication; a bandwidth cap
  (token bucket with a queue); an MTU (drop over size); a TCP model for the WebSocket path (in-order, a loss holds
  everything for one RTT plus RTO).
- **Presets:**

| Preset | RTT | Jitter | Loss | Other |
| --- | ---: | ---: | ---: | --- |
| `lan` | 2 ms | 0 | 0 | |
| `good` | 40 ms | 2 ms | 0.1 % | |
| `m2-gate` | 100 ms | 5 ms | 1 % | |
| `wifi` | 60 ms | 20 ms | 2 % in bursts | 0.5 % reordering |
| `bad` | 200 ms | 40 ms | 5 % | 1 % reordering, 1 % duplication |
| `ws-fallback` | 100 ms | 5 ms | 1 % | TCP model |

- **Clients.** Headless `ClientSession` plus `Predictor` (native), frames at 60 and 144 Hz on virtual time, inputs
  from a journal seat or a scripted scenario.
- **Latency.** `amper netsim latency` (and `netsim::run_latency`) runs one 60 Hz client that presses an attack at
  an always-in-reach target every 23 ticks on `m2-gate` and `bad`, seed 7 by default. It reports press-to-visible
  hit latency (median, p95), the authoritative copy's delivery, and the remote-unit delay (`C - R` in ms), for
  unkeyed hits on the render clock, keyed hits, and keyed hits with 60 Hz snapshots and the interval floor.
- **Report** (JSON plus a table): bytes per section, kB/s per client, snapshot size mean/p95/max, deferred
  entities, dropped cues, keyframes, substituted ticks, margin histogram, clock error against the true server tick,
  input-lead reserve, interpolation holds, corrections by cause, replay ticks, sim tick time.

### 10.2 Codec tests

- **Round trip:** for random view sequences (entities entering, leaving, moving, changing lists; slot reuse;
  every field type and attribute), `decode(base, encode(base, cur)) == cur` exactly for any baseline in the ring.
  `proptest` in CI; `amper fuzz codec --cases 1000000` before each landing (stable toolchain; `cargo-fuzz` needs
  nightly).
- **Checkpoint exactness:** delta-code against random earlier captures and decode bit-identically. Cover -0.0,
  subnormals and every f32 pattern in a sweep.
- **Garbage:** random bytes, truncations and bit flips return `Err`; never a panic, never more work than the
  datagram's size bounds.
- **Golden bytes:** fixed views encode to committed byte files; `(PROTOCOL, SCHEMA)` pinned (3.6).
- **Shadow decode** (4.5 step 7) on in debug builds and in every netsim run.

### 10.4 Prediction

Compare native and wasm checkpoints for identical inputs. Use netsim to measure `checkpoint_matches` and
corrections by cause.

### 10.5 Timing, transport and server

- Clock: in `m2-gate` and `wifi`, `|C - true tick|` p99 under 1 tick after 2 s; no resync except on injected 300 ms
  steps. Margin stays in 1-2 ticks; substitutions under 0.1 % of ticks in `m2-gate`.
- Interpolation: no holds in `m2-gate`; holds recover without a visible jump in `bad`.
- Transport: quinn loopback WebTransport and WebSocket echo and match tests in CI; the spike 1 harness for Chrome,
  Firefox and Safari against a dev server with certificate hashes; the wasm32 client crates build in the gate.
- Reconnect: cut a client's transport mid-match, rejoin with the token within 60 s: keyframe, prediction resumes,
  stale datagrams dropped by generation and session.
- Server: zero sim-thread allocations over 10,000 ticks. Send-queue overflow closes the affected link with code 3.

### In-process transport

The server loop runs over `MemTransport` without the `server` IO feature, including on wasm32.
`.cargo/config.toml` sets `web_sys_unstable_apis` for `web-transport-wasm`.
