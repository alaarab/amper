# Host accounts and a lobby

Use one signing key per operator and one lobby per game. The accounts service
stores players in SQLite. Set `LOBBY_ACCOUNTS` to save friends there too.
Otherwise friend links end when either player disconnects. The lobby keeps parties and listings in memory.
Restarting it disconnects players and clears that state.

## 1. Build from a fresh clone

Start in the repository root with Rust 1.100, a C toolchain and OpenSSL.
Cargo needs only crates.io. The test generates its own credentials and uses
loopback. Run it again offline after the first build.

```sh
cargo build --locked -p amper_accounts --features service -p amper_lobby
cargo test --locked -p amper_accounts --features service,client --bin amper_accounts self_host
cargo test --locked --offline -p amper_accounts --features service,client --bin amper_accounts self_host
```

## 2. Generate your keys

Keep this shell open. Use a new directory outside the checkout. Keep the
32-byte Ed25519 seed private. The second command pair makes a short-lived
local TLS identity for both listeners.

```sh
umask 077
export STACK_DIR="$HOME/amper-local"
mkdir "$STACK_DIR" && mkdir "$STACK_DIR"/{data,tls,signing,public}
export ACCOUNT_SEED="$STACK_DIR/signing/seed" ACCOUNT_KID=first
export ACCOUNT_CERT="$STACK_DIR/tls/cert.pem" ACCOUNT_TLS_KEY="$STACK_DIR/tls/key.pem"
export LOBBY_KEYS="$STACK_DIR/public/keys.json" LOBBY_GAME=arena
( set -C; openssl rand 32 > "$ACCOUNT_SEED" )
target/debug/amper_accounts --public-keys > "$LOBBY_KEYS"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 10 \
  -subj /CN=localhost -addext 'subjectAltName=IP:127.0.0.1' \
  -addext 'basicConstraints=critical,CA:FALSE' \
  -keyout "$ACCOUNT_TLS_KEY" -out "$ACCOUNT_CERT"
```

Back up the seed privately. Give the lobby only the public JSON and its TLS
files. Stop accounts before copying the database or use SQLite's backup API.

## 3. Start both services

For local processes, run these commands in the same Bash shell.

```sh
export ACCOUNT_DB="$STACK_DIR/data/accounts.sqlite" ACCOUNT_BIND=127.0.0.1:9443
export LOBBY_BIND=127.0.0.1:9444 LOBBY_CERT="$ACCOUNT_CERT" LOBBY_TLS_KEY="$ACCOUNT_TLS_KEY"
target/debug/amper_accounts & accounts_pid=$!
target/debug/amper_lobby --accounts & lobby_pid=$!
curl --max-time 5 --retry 4 --retry-all-errors --retry-delay 1 --fail --cacert "$ACCOUNT_CERT" https://127.0.0.1:9443/v1/keys
```

The lobby takes 256 players at a time. Set `LOBBY_PLAYERS` to another number to change that. The next player's
connection closes with code 11 and `amper_net::flow::Failure` words it "The server is full. Please try again in a
moment." A client built before this version sees an ordinary lost connection.

Stop them with `kill "$lobby_pid" "$accounts_pid"`. The positional address
form of `amper_lobby` runs the separate plaintext guest demo. Always use
`--accounts` for signed joins.

## 4. Run the same setup in containers

Stop the local processes first. Docker also needs access to the Rust and
Debian base images. Use the same files and ports. Run as the owner of the
private directory so SQLite can write there.

```sh
export HOST_UID="$(id -u)" HOST_GID="$(id -g)"
export COMPOSE_FILE=examples/self-host/docker-compose.yml
docker compose up --build -d
docker compose logs
```

Use the curl check above. Run `docker compose down` to stop. The bind mounts
keep the database and keys across container replacement.

## 5. Connect a native game

Enable `client` on `amper_accounts` and `client-native` on `amper_net`.
Set the account origin to `https://127.0.0.1:9443`, the lobby authority to
`127.0.0.1:9444` and the game ID to `arena`. Pass these from game settings.
For local testing, ship the public certificate to the client and compute
its SHA-256 pin with `openssl x509 -in "$ACCOUNT_CERT" -outform DER | openssl dgst -sha256`.
Use the 64 hex digits as `pin`.

```rust,ignore
use amper_accounts::client::AccountService;
use amper_net::{client::Join, transport::{Channel, ConnectConfig, JoinProtocol, connect, parse_cert_hash}};
use std::time::Duration;

let mut accounts = AccountService::pinned(&origin, config_dir, &cert_pem)?;
// Call create instead for a new player.
accounts.sign_in(username, password).await?;
let ticket = accounts.ticket(&game_id).await?;
let mut config = ConnectConfig::new(authority);
config.cert_hash = Some(parse_cert_hash(&pin).ok_or("invalid pin")?);
let mut join = Join::new(connect(&config), JoinProtocol::new(1, 2, 3, 4))
    .with_ticket(ticket);
join.wait(Duration::from_secs(10))?;
let mut lobby = join.ready()?;
let mut buffer = Vec::new();
// In the frame loop, collect control payloads in order. For each payload:
if let Some(part) = payload.strip_prefix(&[1, 6]) {
    buffer.extend_from_slice(part);
    lobby.send_frame(Channel::Control, &[1, 5])?;
} else {
    buffer.extend_from_slice(payload);
    let updates: Vec<amper_net::lobby::Update> = serde_json::from_slice(&buffer)?;
    buffer.clear();
    // Apply updates. Send this once after the complete Ready reply.
    if waiting_for_ready {
        waiting_for_ready = false;
        lobby.send_frame(Channel::Control, br#""CreateParty""#)?;
    }
}
```

Run blocking waits off the render thread. Poll the transport each frame.
Wait for the full reply before sending the next action. Read ordinary replies as JSON `Vec<amper_net::lobby::Update>`. Ready and
each JSON `Action` return a snapshot. Send `Refresh` for changes from peers.
In local mode, refresh once per second while the panel is open. For shared friends, use [the versioned exchange](friends.md#connect-the-social-page). Keep the buffer between
frames. Set `waiting_for_ready` to true when opening the connection.
Social IDs are decimal account numbers. Only one connection per account
can join. Request a fresh ticket for each connection. Keep session tokens
in the account client. For match admission use another signed account ticket.
The reference lobby’s separate `Action::Ticket` token has no redemption
endpoint in authenticated mode.

## 6. Deploy and rotate

Use separate trusted certificates for your public hostnames. Publish
accounts on TCP and the lobby on both TCP and UDP. Change the loopback
port mappings accordingly. Use `AccountService::new` and leave `cert_hash`
unset with public certificates. Restart after renewing TLS. Keep clocks
synchronized. Give each game a distinct audience.

Generate a second seed under a new name. Export the combined public file
before switching signers.

```sh
( set -C; openssl rand 32 > "$STACK_DIR/signing/next" )
ACCOUNT_SEED="$STACK_DIR/signing/next" ACCOUNT_KID=second ACCOUNT_PUBLIC_KEYS="$LOBBY_KEYS" \
  target/debug/amper_accounts --public-keys > "$STACK_DIR/public/both.json"
```

Install the combined file as keys.json and restart every verifier first.
Switch accounts to the new seed and ID together. For Compose, change the
seed path to /signing/next and export ACCOUNT_KID=second before recreating
accounts. After five minutes plus clock skew, export just the new public
key without ACCOUNT_PUBLIC_KEYS and restart verifiers with that file.
For a compromised key, remove its pin immediately. See
[account service](account-service.md) for session handling and game server policy.

## 7. Share friends between games

1. Back up `ACCOUNT_DB` with SQLite’s backup tools. Upgrade this one account
   service to 0.3.3 before upgrading any lobbies. Give each game lobby
   its own `LOBBY_GAME` and bind address.
   Use a short, readable game ID. It appears in presence labels.
2. Generate a separate secret for each lobby. For example, use the following
   commands for two game IDs. Keep these files off clients and out of source
   control.

   ```sh
   umask 077
   openssl rand -hex 32 > arena.key
   openssl rand -hex 32 > garden.key
   printf '{"arena":"%s","garden":"%s"}\n' "$(cat arena.key)" "$(cat garden.key)" > lobbies.json
   export ACCOUNT_LOBBY_KEYS="$PWD/lobbies.json"
   ```

   Restart the account service with this variable. Set `LOBBY_SOCIAL_KEY`
   to the path of the matching key file on each lobby host. For example,
   set `LOBBY_SOCIAL_KEY="$PWD/arena.key"` for `LOBBY_GAME=arena`.
   This proves the lobby admitted the player before it publishes presence.
3. Set `LOBBY_ACCOUNTS` on each lobby to the same HTTPS account origin.
   For a private certificate, set `LOBBY_CA` to the path of its PEM trust root.
   Use a hostname on the certificate. Pass these variables into the lobby
   container too if you run one. Start the lobby with `--accounts`.
4. Use the same public keys for admission. The lobby forwards the verified
   play ticket to `POST /v1/friends` over HTTPS. Keep the returned social
   session private. It expires after 24 hours or when the login ends.
   Signing out revokes that login’s social sessions. A password change
   revokes all of them. If the initial exchange times out and a refresh
   asks you to reconnect, close the connection and join with a fresh ticket. Exchange each ticket only once. The newest 32
   unclaimed tickets per login and 16 active social sessions per account
   can use the social endpoint. A service outage leaves saved links intact.
   Local party and listing actions still work. New invites and friend joins
   require a fresh relationship check.
   The lobby applies account replies in the poll that receives them, even
   during a chunked response. It installs all ready lists first.
   The requester’s reply alone decides if the request started after
   the lobby installed the other player’s last list. Acceptance normally
   takes effect immediately. If the lobby installs that list during the
   request, including in the same poll, it must name the requester as a
   friend to show what game the other player is playing. The reported
   game must also agree with that list’s active-game flag. This lobby’s
   game requires an active list and any other game requires an inactive
   list. On disagreement, `FriendsV1` sets the contact’s game to `None`.
   The lobby never infers a missing game from the flag. Legacy replies
   carry only the local snapshot for presence.

   For online status here, advertised parties, invites, joins and accepting
   invitations, the overlapping list must also confirm that this lobby’s
   game is active for the other player. Online status here requires a live
   connection and account presence, which expires after 90 seconds.
   To recover on the next refresh using the requester’s reply alone,
   start it after the lobby installs the other player’s list.

   Each player’s own latest account reply here determines their active
   game. Another player’s list showing them elsewhere cannot update it.
   A switch can go unnoticed until the lobby learns of it. The lobby
   orders requests by start time here. The account service may read
   overlapping requests in the opposite order.

   Actions run in connection order after all ready lists are installed.
   A refresh processed before a permitted invitation misses it until the
   next friends response. An older refresh processed afterward carries
   the invitation even if the friendship still appears pending. The
   stock screen shows it once a later list confirms the friendship if
   the invitation is still valid, the recipient is in their active game
   and they are not already in a party.

   A recipient check started after the invitation request prunes it if
   the friendship is gone. An active-game reply also prunes it if the
   sender is absent from that game. An inactive reply hides invitations
   and keeps them while the friendship stands. Successful Remove and
   Block actions clear invitations both ways regardless of start order.

   The lobby restores lists on reconnect for six seconds, up to 4,096
   disconnected accounts. A missing list normally leaves the requester’s
   list in control. When a list expires or is evicted, the lobby compares
   the start order of requests already underway with the installation
   order of the forgotten list. Requests started before that installation
   cannot establish presence or access for any account without a list
   here, even an unrelated account. Reply age plays no role. Start a
   fresh request to retry.
   A reply encoded before a removal can arrive afterward with its earlier
   snapshot. Removal leaves existing party members in place. A change
   elsewhere between the account service’s read and the next lobby poll
   can still go unseen if neither list reports it.
5. Check the lobby before upgrading clients. The lobby posts an empty
   JSON object to `/v1/friends` before admission. A 404 or 405 selects local
   friends and omits `friends_v1` in Ready. This works with 0.3.1 accounts.
   Other responses, connection failures and the five-second timeout keep
   shared mode. Fix the service or credentials if friend actions fail.
   The lobby probes again after five minutes when empty. Restart it to
   probe immediately. A connected group never changes modes mid-session.
   If the probe failed during an outage and a later request returns 404
   or 405, the lobby logs “The account service does not have shared friends”
   once until a successful reply. Check that the proxy forwards POST to
   `/v1/friends`. Upgrade the account service to 0.3.3 or later. Drain the
   lobby and restart it to check the route again. Rejoin with fresh tickets.
6. Upgrade clients last. Sign in with two accounts. Follow [the Social steps](friends.md) and
   restart the lobby. Reconnect to see the saved list. Party seats and
   advertisements last only for the current lobby session.
