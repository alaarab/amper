# Follow two players into a match

1. From the repository root, run `cargo run -p amper_client --features net-server --example online_flow`.
   The example starts a temporary local server. Rin invites Kai through the reference lobby. Kai accepts.
   Both clients accept the ready check and join over QUIC.

2. Read each client's `JoinReport`. Times start when that client dials.
   The welcome confirms compatibility and assigns a seat.
   Compare `ready_sent` with `first_snapshot`.
   The example calls `set_first_step_keyframe(true)` so a new seat can get a snapshot
   on the next simulation step, even between scheduled snapshots.

3. Find the first text frame under each report.
   `@` marks your seat and `+` marks the other player.
   The example records `first_frame` after drawing both players.
   Both clients return to the hub with their party intact.

4. Add `-- .scratch/flow` to the command to save the gallery on a machine with a GPU.
   Open `dusk-1280x720-Loading.png`. One player is ready while the other loads the model.
   Compare it with `clay-390x844-Loading.png` to see the same progress on a narrow screen.

5. In your own client, keep the connection screen visible while you poll the join.
   Pass each observation to `Flow::observe` with the player's ID.
   Send `Event::BeginLoad` with the roster before reporting asset progress.
   Use `Failure::advice` for the message and recovery action if the connection closes.

6. When an empty party slot emits `online.party_slot`, call `screens.friends`
   with a slice of `FriendRow` values and push `Page::Social`.
   Give each friend a stable ID, a name and a short presence label.
   On `online.invite`, use the action index to look up the ID in the displayed slice.
   Send the invite through your social provider. Wait for acceptance before filling the seat.

## Use account friends

1. Enable the client's `net` feature and load `Screens::load_shared`.
2. Open `Page::Social` from a party slot. Follow [Connect the Social page](friends.md#connect-the-social-page)
   to send the player's actions to the authenticated lobby.
3. Enter an exact display name or a shared code including the `#`. Choose
   **Add**. The other player can accept or decline in any connected game.
