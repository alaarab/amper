# Run your own account service

Share one account database across games. Each game server checks a short-lived
ticket locally. Only the account service receives passwords and session tokens.

## 1. Prepare the service

Pick a DNS name and get a TLS certificate for it. Run one service process as
a dedicated user. Give it a private directory on persistent storage.
Set the following variables in that user's shell. Supply your own listening
address including the port, certificate chain and PEM private key.

```sh
umask 077
export ACCOUNT_BIND="${LISTEN_ADDRESS:?}"
export ACCOUNT_CERT="${CERTIFICATE_CHAIN:?}"
export ACCOUNT_TLS_KEY="${PRIVATE_KEY:?}"
export ACCOUNT_DB="$PWD/accounts.sqlite"
export ACCOUNT_SEED="$PWD/signing.seed"
export ACCOUNT_KID=first
```

Generate the signing seed **once**. Keep it separate from the TLS key. Back
up the seed and database privately. Stop the service before copying SQLite
files or use SQLite's backup command.

```sh
( set -C; openssl rand 32 > "$ACCOUNT_SEED" )
```

## 2. Start the HTTPS listener

From the engine workspace, with the same environment, run

```sh
cargo run --release -p amper_accounts --features service
```

The service creates the tables on first start. Restart it after renewing
the TLS files. It limits attempts by the connecting IP address. Put clients
in direct contact with the listener to keep their limits separate.

## 3. Pin the public keys

Set `ACCOUNT_ORIGIN` to the HTTPS origin players will use. Include the port
if needed. Fetch the keys over a trusted connection.

```sh
curl --fail --proto '=https' "${ACCOUNT_ORIGIN:?}/v1/keys" -o keys.json
```

Distribute this public JSON file to your game servers. It maps each key ID
to 32 public bytes. Pick a distinct game ID for each title. Keep server
clocks synchronized. Use the same game ID on both ends.

```rust,ignore
use amper_accounts::ticket::Verifier;
use amper_net::transport::{ControlPolicy, Guests};

let keys = serde_json::from_slice(&std::fs::read("keys.json")?)?;
let policy = ControlPolicy::without_chat(protocol.join)
    .with_accounts(Verifier::new(keys).for_game(game_id), Guests::Refuse);
```

Pass the policy to your listener. Read `transport.player(conn)` at admission
or `seat_link.player(&transport)` for a live seat. Key progress by
`player.account`. With `Guests::Allow`, older clients without tickets have
no player identity. Device guests have a player with `guest` set. Invalid
tickets always close with `close_code::UNAUTHORIZED`.

## 4. Sign in and join

Enable the `client` feature on `amper_accounts`. Supply a private config
directory on native platforms. The browser keeps the token in the client
instance for the page lifetime. Native clients can use `AccountService::pinned`
with a private CA in PEM format. Browsers use the browser trust store.

```rust,ignore
use amper_accounts::client::AccountService;

let mut accounts = AccountService::new(&origin, config_dir)?;
if accounts.remembered() {
    accounts.resume().await?;
} else {
    accounts.sign_in(username, password).await?;
}
let join = join.with_ticket(accounts.ticket(&game_id).await?);
```

Use `create` for a new player or `guest` for a device guest. Call `claim`
while signed in as that guest to keep the same account ID.

A guest has no password, so the session on the device is the only way back to
its progress. `guest` returns the guest this device already has and makes a
new one only if there is none. Without a connection it fails and keeps the
session. If a player signs in to another account, the guest waits on the
device for the next `guest` call. In a browser it waits until the page closes.
Several running copies of a game can share the config directory.

`sign_in` and the other password calls also succeed if the session cannot be
stored. It then lasts as long as the client. `guest` returns `Storage` if it
cannot read or store the only key to the guest. A new guest is then not signed
in, so nobody plays an account that is lost on exit. Tell the player and call
`guest` again: it tries to store the same guest. The config directory must be on
a file system with file locks.

Sign out with `sign_out`. That ends a guest for good. A password change replaces the session and revokes older ones.
Tickets remain valid for five minutes. Treat them as bearer credentials.
Request a fresh one before each join.

## 5. Add the menu

Enable `screens`. Load a font, set `UiScale::Auto` and call
`AccountScreens::load(&mut ui, theme)` from `amper_accounts::screens`.
Start with `amper_ui::online::DUSK` or supply a theme with the same styles.

Call `push(&mut ui, &accounts)` once. Pass UI action names to
`action(&mut ui, name)`. Both calls can return an action. Run
`action.run(&mut accounts).await` on your async executor and pass its result
to `finish(&mut ui, &result)` on the UI thread. A successful session shows
the player name. A guest can claim the account from that screen. If the
resume failed for lack of a connection, "Play as guest" and "Create account"
go on with the guest that this device holds.
The `account.continue` action pops the menu. Use it to enter the game.

## 6. Rotate the signing key

Generate a new seed under a new filename. Pick a fresh key ID of at most
64 ASCII letters, digits, underscores or hyphens. Run a staging listener
with a separate database and the new key. Set `ACCOUNT_PUBLIC_KEYS` to
the old public JSON file. Fetch the combined keys from staging and deploy
them to all game servers first. Switch the production seed and ID and keep
the old public file configured. After five minutes and any clock skew,
remove the retired key from the pins and unset `ACCOUNT_PUBLIC_KEYS`.
Restart the listener and reload the game server pins.
