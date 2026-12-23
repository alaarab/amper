# Export a dedicated server

1. Run `amper export server` at the workspace root. Cargo builds the
   two-player example in release mode with the `amper_net/server` feature.
   Run `examples/self-host/check-server.sh` to check the dependency tree.
   The binary needs no display, GPU, audio device or client assets.

2. Run `./dist/server`. Connect to `127.0.0.1:9445` over WebTransport
   or secure WebSocket. Pin the development certificate hash printed at
   startup. Use `amper_net::client::Join` with `amper_server::JOIN`.
   Call `wait` with a timeout, then `ready`. The example uses protocol
   version 2 and generation 1. Each player controls one runner.
   Run `cargo test -p amper_server --test process -- --nocapture` on Linux
   to see two clients join and the memory used by one live match process.

3. Read `curl http://127.0.0.1:9090/health` and
   `curl http://127.0.0.1:9090/metrics`. The gauges show the simulation
   tick and connected players. Keep this HTTP port private.

4. Save this file as `server.json` and run
   `SERVER_CONFIG=server.json ./dist/server`.

   ```json
   {
     "bind": "127.0.0.1:9445",
     "admin": "127.0.0.1:9090",
     "handoff": "match.json"
   }
   ```

   Each field has an environment override. For example,
   `SERVER_ADMIN=127.0.0.1:9091` changes the probe address.
   For an external listener set `cert` and `key` to PEM paths.
   Set `keys` to the accounts public keys file and `game` to the
   lobby game ID. Use `Join::with_ticket` with an accounts ticket.
   Only loopback allows anonymous play.

5. Stop with Ctrl+C or SIGTERM. With `handoff` set, wait for a successful
   exit before starting the replacement with the same file. Use a separate
   writable directory for each match. The replacement restores the world
   and reserves authenticated seats by account. Clients must reconnect.
   Anonymous seats follow join order. Transport queues and unprocessed
   inputs are discarded. Move the file aside to start a fresh match.
   A forced kill can lose progress since the last clean stop.

6. To use your own rules, copy the small binary in
   `crates/amper_server/src/main.rs` into a server-only package.
   Give the binary and package the same name. Depend on `amper_server`
   and your shared rules. Pass your world, replicator, seat count and
   session config to `serve`. Set the last two type parameters to your
   unit and effect slot counts. Keep persistent state in the serializable
   world. Implement `PartialEq` for the world and compare every persistent
   field. See [Test a server handoff](test-handoff.md).
   Change generation when the save format changes.
   Run `amper export server --package my_server --out dist/my_server`.
   Use a checked-in Cargo lockfile. The exporter disables default features.

7. Build on Linux x86_64 or ARM64. To cross-build, install the target
   Rust standard library, C compiler and linker. For example, with
   `gcc-aarch64-linux-gnu` installed, run

   ```sh
   rustup target add aarch64-unknown-linux-gnu
   CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
   CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
   amper export server --target aarch64-unknown-linux-gnu --out dist/server-arm64
   ```

8. For containers, follow [Host accounts and a lobby](self-hosting.md).
   Create `mkdir -p "$STACK_DIR/match"` as the stack user before running
   `docker compose --profile match up --build` in `examples/self-host`. The `match` service shares public keys and TLS files with
   the lobby. Connect clients directly to port 9445 with their tickets.
   The example runs one match per process.

## Match lifecycle

Set `wait_for_players` to true or set `SERVER_WAIT_FOR_PLAYERS=true` to
wait for every seat before the first tick or after a restart. By default
the clock runs immediately. A finished match stays finished on restore.
Move its checkpoint aside before starting the next match. The server
calls your detach handler before saving. Put persistent data in the
world. Use JSON-compatible map keys and finite floats. Test a save and
restore with your own game data. Rebuild per-connection state when each player attaches.

Use `/health` for liveness and `/ready` to find a running host with a
free seat. A full, fully reserved or finished match returns HTTP 503 on `/ready`.
The metrics include stalls and missed tick deadlines. The first stdout
line is JSON with the bound addresses, certificate pin and initial tick.

The exporter checks the selected target's Cargo tree for known client
libraries before building. Embed small rule tables or collision data
with Rust's `include_bytes!`. For large data, mount your own read-only
directory and load it before calling `serve`. Export copies the executable
only. Use a new generation when the game data changes.

## When a player drops and comes back

A dropped connection looks alive until it times out. A player who connects again gets their own seat back at once
and the old connection closes with code 4. The proof is in the play ticket: the account service signs into it which
sign-in asked for it, and both connections must name the same account and the same sign-in. The same account signed
in on another device is refused until the old connection has ended, and so is a ticket from an account service
older than this version.

A server of your own can ask `ServerTransport::same_login(old, new)` and then forget the old connection, detach it
and close it with `close_code::REPLACED` before it admits the new one.

## Serve browsers and pinned clients from one server

Browser WebTransport limits certificates pinned by hash to 14 days of
validity. If installed clients pin a long-lived leaf, keep that PEM pair in
`ServerConfig::certificates`. Point a separate DNS name at the same server
and add a publicly trusted certificate for it when binding the listeners.

```rust,ignore
let browser = CertificateConfig::pem("fullchain.pem", "privkey.pem");
let server = QuicServer::bind_with_named_certificates(
    config,
    vec![("web.example.com".into(), browser)],
)?;
```

Browsers connect to `https://web.example.com:4433/match` using the listener's
port. Omit `certHash` so the browser verifies the public chain. WebTransport
and secure WebSocket both select the certificate by the TLS server name
(SNI). Names match exactly, ignoring ASCII case. Connections without SNI
and other names receive the default certificate and keep the same pin.
Use unique DNS names for these entries. IP literals, wildcards and
development identities are rejected.

Use Certbot with HTTP-01 or DNS-01 to obtain and renew the browser
certificate. Have a renewal hook stage the full chain and private key
beside their destinations and atomically rename each file into place.
Amper checks each pair's modification times and lengths every 30 seconds.
A broken or mismatched pair keeps its previous identity and retries on the
next check. Other pairs can still update. Call `server.reload_pem()?` to
load all pairs immediately. Existing connections stay open.
