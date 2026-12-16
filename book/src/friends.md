# Add a friend across games

1. Sign in and open **Friends** from an empty party seat. Share the code
   under the title or tell the other player your display name.
2. Type their full name or `#` code. Choose **Add**. Names ignore letter case.
   **Request sent** means the other player can now accept. Choose **Cancel**
   to withdraw it. Each account gets ten attempts per minute, including misses.
   You can have up to 500 relationships, including blocks and pending requests.
   The inbox holds up to 100 incoming friend requests.
3. On the other account, choose **Accept** or **Decline**. Choose **Block**
   on a request or friend to stop requests and hide presence. **Unblock** allows new requests.
   To end a friendship without blocking, choose **Remove**.
4. Look for **In** followed by a game name. To play together, enter the same
   game and lobby with that game active for both of you. Have one friend
   create a party and advertise it. The
   other player can now choose **Join**.

In shared mode, use the exact display name or friend code. Decimal account
IDs cannot start a friendship. They still identify existing requests and
friends when accepting or removing them.

## When friend changes take effect

The lobby applies account replies in the poll that receives them. If a
Browse response still has chunks in flight, only delivery waits. The
friend response describes the party and presence at that poll.

A reply prepared before a removal can arrive afterward with the earlier
snapshot. Removing a friend leaves them in any party they already joined.

If your request starts after the lobby installs the other player’s last
list, your reply alone decides. You can usually play as soon as you accept.
If the lobby installs their list during your request, three rules apply.
The lobby installs all lists from the same poll before handling actions
in connection order, so these rules also cover replies in the same poll.

- To show which game they’re playing, their list must name you as a
  friend.
- The reported game must agree with their list. In One, you can see
  **In One** only if their list says One is active, and **In Two** only
  if it says One is inactive. If the reports conflict or your reply
  names no game, the friend appears offline, unless you hold a valid
  invitation from them: the stock screen then shows **Party invitation**,
  and the lobby checks access again when you accept.
- To show them online here or show their advertised party, their list
  must also confirm this is their active game. Inviting them, joining
  them and accepting their invitation require the same confirmation.

An older refresh can carry a new invitation even when the sender appears
offline or the friendship still appears pending. The stock screen shows
the pending contact’s invitation once a later list confirms the friendship,
provided the invitation is still valid, you’re in your active game and
you haven’t already joined a party.
If the lobby handles your refresh before the invite in the same poll,
look for it in your next friends response.

A check started after the invite request drops the invitation if the
friendship is gone. In your active game it also drops invitations from
friends absent from that game. In an inactive game it hides invitations
and keeps them while you remain friends. A successful Remove or Block
clears invitations both ways regardless of request order.

The lobby keeps up to 4,096 disconnected players’ lists for six seconds
and restores them on reconnect. If the lobby has no list for someone,
your list normally suffices. When the lobby forgets a list, it checks
requests already in progress against the time it installed that list.
A request started before installation cannot establish presence or access
for **any** player whose list the lobby lacks. The age of the reply
doesn’t matter. Refresh to retry.

The lobby takes your active game from your own latest account reply here.
A friend’s list showing you elsewhere does not change it. The lobby can
miss a game switch it has yet to hear about. It orders requests by when
it starts them, and the account service can read overlapping requests in
the opposite order.

## Roll out shared friends

1. Upgrade the account service to 0.3.3 first. Back up its database and set
   the lobby keys before starting the service.
2. Upgrade and configure the lobbies. Each lobby probes `POST /v1/friends`
   before admitting players. A 404 or 405 selects the 0.3.1 local workflow.
   A timeout, connection failure or server error keeps shared mode selected.
   Friend actions then require service recovery. Local parties still work.
3. Upgrade clients last. Check Ready on every connection. To switch modes
   after upgrading a live service, restart the lobby or let it empty after
   the five-minute probe interval. Reconnect clients with fresh tickets.

## Connect the Social page

1. [Configure your lobbies](self-hosting.md#7-share-friends-between-games).
   Enable the `net` feature of `amper_client`. Finish the normal Ready exchange.
   Check `amper_net::lobby::shared_friends(&ready_bytes)` on the full reply.
   If false, keep `Screens::load` and [the original invite flow](online-flow.md).
   Send no versioned messages to that lobby. If true, load the UI with
   `Screens::load_shared(ui, DUSK)?`. Keep one
   `amper_client::net::friends::Friends::default()` per connection.
2. Send `Friends::refresh()` immediately after Ready to register presence.
   Push `Page::Social` when the player opens Friends. Refresh every 30 seconds
   while connected. Account presence expires after 90 seconds. Online
   status in this lobby also requires a live connection. If two games
   are open, the newest active ticket wins. Signing out clears its presence.
3. [Reassemble control frames](self-hosting.md#5-connect-a-native-game).
   Wait for each full reply before sending another action. For a
   `SocialRequest::FriendsV1` frame, decode `amper_net::lobby::SocialReply`
   and call `friends.show(&screens, ui, game, reply)`. Use the exact lobby
   game ID. Keep the usual `Vec<Update>` handler for regular actions.
4. Capture `let revision = friends.revision();` before processing input.
   Pass it with each Social button's name and list index to the controller.
   A new reply invalidates old input. Press Remove, Block, Cancel or a
   friend request’s Decline twice on the same row to confirm. Accepting or
   declining a party invitation takes one press and returns regular updates.
   Handle Back in your menu. Keep the index paired with the displayed
   list until the action is sent.

   ```rust,ignore
   if let Some(frame) = friends.action(&screens, ui, revision, &name, index) {
       let social = serde_json::from_slice::<amper_net::lobby::SocialRequest>(&frame).is_ok();
       lobby.send_frame(Channel::Control, &frame)?;
       waiting_for_social_reply = social;
   }
   ```

5. Create a party before inviting. Send `Action::Advertise(true)` to let
   local friends join. Choose **Accept** or **Decline** on a party invitation.
   Join, Invite and party invitation responses use regular lobby replies.
   Refresh after each reply. If the service returns a temporary error, retry
   with `Friends::refresh()` once it recovers. If prompted to reconnect,
   request a fresh play ticket and repeat step 1. Before joining, the
   lobby checks the local party and applies the friend and active game
   rules above. Ready and local actions like Browse and Leave skip HTTPS.
   Their replies only carry local state. Keep the displayed friends until a
   Social reply arrives. If overlapping lists hide presence or prevent
   a join, your next refresh can rely on your reply alone only if it
   starts after the lobby installs the other player’s list. Another
   overlapping refresh still needs both lists to agree.

## Keep the party responsive

1. Prefer one request at a time. Finish any chunked reply with `NEXT` before
   sending another action. Keep at most one local action outstanding alongside
   a versioned refresh. Wait for its complete reply before sending another.
2. If a Social refresh is waiting on HTTPS, you can still send Leave or Browse.
   The lobby handles each on the poll that receives it. Network transit
   and the game's polling cadence can add delay.
   If the first chunk is already in flight, the lobby finishes that reply
   first. It then runs queued local actions in arrival order. It refuses the
   connection on a ninth queued action to bound memory. The one-action rule
   above keeps a client below that limit. Local-only lobbies still require
   strict serialization, as in 0.3.1.
3. Expect these local replies to overtake the pending Social reply. Read local
   replies as regular updates. Use a versioned refresh when pipelining so the
   Social reply is distinct. Keep ordinary legacy requests serialized.
4. While the account service cannot be reached, legacy refreshes report
   `Account service unavailable` once per connection until the next
   successful account response. Other refresh errors, such as rate limiting
   or an invalid account response, are reported every time. Failed changes
   still return errors. Reconnect with a fresh ticket if the service asks
   you to.
