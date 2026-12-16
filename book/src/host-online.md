# Host your own online play

1. Start a guest server from the engine checkout.

   ```sh
   cargo run -p amper_lobby -- 127.0.0.1:4100
   ```

   Run one process per game. For a trusted LAN, replace the loopback address
   with the host's LAN address. Use a private tunnel for remote players.
   The example uses plain TCP and trusts guest names. Keep it off the public
   internet. It does not authenticate accounts or save data to disk.

2. Open two terminals. Run `nc 127.0.0.1 4100` in each. Type `alice` in
   one and `bob` in the other. Use a unique name of 1 to 32 ASCII letters,
   digits or underscores. Each connection gets a social snapshot.

3. Send one JSON action per line. In Alice's terminal send
   `{"Request":"bob"}`. In Bob's terminal send `"Refresh"` and then
   `{"Accept":"alice"}`. Each reply is an array of updates. Refresh at
   least every 30 seconds. After 90 seconds of inactivity the connection
   closes and the guest loses their friends, party seat and listing.

4. As Alice send `"CreateParty"` and then `{"Invite":"bob"}`. As Bob
   send `"Refresh"`. Copy the token from the second field of the invite
   into `{"Respond":{"token":"2","accept":true}}`. Send `{"Ready":true}`.
   Alice can refresh to see both seats and send `{"Transfer":"bob"}`.
   Parties hold four players.

5. Publish a listing as Bob. Alice can request all rooms for protocol 1
   with `{"Browse":1}`. Bob can withdraw the listing with `"Close"`.

   ```json
   {"Host":{"name":"Practice","mode":"duo","region":"local","protocol":1,"slots":2,"filled":2}}
   ```

6. Run your own match server. Each player sends `"Ticket"` and forwards
   the returned string to it. On a new TCP connection to the lobby, the
   match server sends `redeem TOKEN` followed by a newline. It gets the
   guest name as JSON or `null` on failure. A ticket works once within
   60 seconds. Requesting another invalidates the old one. Keep the
   guest connection open. Your game assigns seats and checks admission.

7. In Rust use `amper_net::lobby::{Action, Update, LobbyService}`.
   For an embedded service, create an `amper_lobby::Server`, call
   `connect` for each guest and use `send` and `poll` on each session.
   For TCP, serialize actions and decode replies as `Vec<Update>` on
   a network thread. Run `cargo test -p amper_lobby` to try the examples.

## Keep friends across games

1. Run the [account service and authenticated lobby](self-hosting.md#7-share-friends-between-games).
2. Set the same `LOBBY_ACCOUNTS` origin in every lobby. Give each game a distinct
   `LOBBY_GAME`. Issue tickets for that exact ID.
3. Try [adding a friend](friends.md) from one game. Sign in to another game
   with the same account. The accepted friend should appear there too.
