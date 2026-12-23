# Keep a server running when a room fails

One bug in one match should not end every match. The engine can run each room
so that a panic closes only that room. Its players read a plain sentence, their
seats are free, the full error is in the log, and the other rooms play on.

## With `ServerLoop`

Call `isolate` once, then ask for failed matches after every `pump`, `advance`
and `receive`.

```rust,ignore
let mut matches = ServerLoop::with_capacity(64);
matches.isolate();

matches.pump(&mut transport, now, |transport, conn, event| { /* joins */ });
for failed in matches.take_failed() {
    lobby.remove_match(failed.room);        // the match generation
    for &conn in &failed.connections {
        seats.forget(conn);
    }
    failed.close(&mut transport);
}
```

## With your own rooms

Keep the rooms in `amper_net::server::rooms::Rooms` in place of a map. It also
knows which connection is in which room, so remove your own map of that.

```rust,ignore
let mut rooms: Rooms<String, Room> = Rooms::default();

rooms.insert(code.clone(), Room::new(seed)).map_err(|_| "code taken")?;
rooms.enter(conn, &code);

// A message for one room.
if let Some(code) = rooms.room_of(conn).cloned() {
    let sent = rooms.run(&code, move |room| room.receive(conn, &bytes));
    outbox.extend(sent.into_iter().flatten());
}

// One step of every room. Results arrive outside the room.
rooms.run_all(
    |_, room| room.tick(clock),
    |_, messages| outbox.extend(messages),
);

for failed in rooms.take_failed() {
    lobby.remove(&failed.room);
    failed.close(&mut transport);
}
```

A room must return its messages and results. It cannot write into a shared
outbox or change the lobby: such a closure does not compile, because a panic
could leave the shared value half changed. Do not wrap it in
`AssertUnwindSafe` to get past the compiler. Return the change and apply it
after the call. A room that shares a value through `Rc<RefCell<_>>` has to hand
that value back in the same way.

## State behind a lock

Use `rooms::edit` and `rooms::read` for a lobby or another value in a `Mutex`.
`edit` works on a copy that replaces the original only when your change
returns. After a panic the value is as it was and the lock is not poisoned.
Copying takes time, so do not use `edit` for a large value on every tick.

The engine's lobby and account services already work this way.

## In the client

A closed room sends close code 10. It does not reconnect by itself, since the
room is gone.

```rust,ignore
Received::Closed(close) if close.is_room_failed() => {
    menu.show(amper_net::server::rooms::ROOM_FAILED);
}
```

The words are "This match had a problem and was closed. Please start a new
one." Show your own translation where you have one. A client built before this
version sees an ordinary lost connection.

## In the log

```text
event=room_failed room=K7QX connections=2 panic: index out of bounds: the len is 4 but the index is 9
at game/src/room.rs:212:18
<backtrace>
```

Keep debug symbols for the server binary, or the backtrace has no names.

## What still ends the process

- A build with `panic = "abort"`. Leave the server on the default, `unwind`.
- A stack overflow, or running out of memory.
- A room that never returns blocks every room on that thread.
- A panic outside a room, such as in your own accept loop.

Run the server under a supervisor that starts it again for these. A server from
`amper_server` holds one match, so a fault there ends the process in order: it
tells the players, keeps the last good checkpoint and exits with an error.

## Test it

Put a room that panics on purpose beside one that must finish. Check that the
second one ends normally, that the freed players can join another room, and that
the lobby still answers.
