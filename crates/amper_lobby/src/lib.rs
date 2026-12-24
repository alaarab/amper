//! One in-memory service per game. Guest names last for one connection.
#[cfg(not(target_arch = "wasm32"))]
pub mod authenticated;
use amper_net::{flow::SERVER_FULL, lobby::*, server::rooms};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const MAX_RETAINED: usize = 4096;
const FAULT: &str = "The lobby could not do that. Please try again.";

// wall-clock: disconnected account retention follows the HTTP timeout.
#[allow(clippy::disallowed_methods)]
fn retention_time() -> Instant {
    Instant::now()
}

#[derive(Clone)]
struct Invitation {
    sender: String,
    party: String,
    started: u64,
}

enum Access {
    #[cfg(not(target_arch = "wasm32"))]
    ContactGame {
        here: bool,
    },
    SameGame,
}

#[derive(Clone)]
struct Membership {
    current_game: bool,
    names: BTreeSet<String>,
    started: u64,
    installed: u64,
}

#[derive(Clone, Default)]
struct Guest {
    friends: BTreeSet<String>,
    // Full account membership, independent of same-game presence. None
    // until the first account answer, and always None for local lobbies.
    account_friends: Option<Membership>,
    requests: BTreeSet<String>,
    invites: BTreeMap<String, Invitation>,
    party: Option<String>,
    advertise: bool,
    listing: Option<Listing>,
    ticket: Option<(String, Instant)>,
}

#[derive(Clone, Default)]
struct World {
    guests: BTreeMap<String, Guest>,
    parties: BTreeMap<String, Party>,
    serial: u64,
    #[cfg(not(target_arch = "wasm32"))]
    account_serial: u64,
    retained: BTreeMap<String, (Instant, Membership)>,
    forgotten: u64,
}

#[derive(Default, Clone)]
pub struct Server(Arc<Mutex<World>>, Option<usize>);

/// The lobby outlives any one guest's fault: the log has the error and the guest is told.
fn told<T>(result: Result<T, rooms::Failure>) -> Result<T, &'static str> {
    result.map_err(|failure| {
        rooms::log(format_args!("event=lobby_failed {failure}"));
        FAULT
    })
}

pub struct Session {
    server: Server,
    name: String,
    pending: Vec<Update>,
}

impl Server {
    /// Takes at most `players` at a time. The next one gets [`SERVER_FULL`] as the error of
    /// [`connect`](Self::connect). `Server::default()` has no limit.
    #[must_use]
    pub fn with_player_limit(mut self, players: usize) -> Self {
        self.1 = Some(players);
        self
    }

    pub fn connect(&self, name: &str) -> Result<Session, &'static str> {
        if name.is_empty()
            || name.len() > 32
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err("invalid name");
        }
        told(rooms::edit(&self.0, |world| {
            if world.guests.contains_key(name) {
                return Err("name taken");
            }
            if self.1.is_some_and(|limit| world.guests.len() >= limit) {
                return Err(SERVER_FULL);
            }
            let account_friends = world.retained.remove(name).map(|(_, list)| list);
            world.guests.insert(
                name.into(),
                Guest {
                    account_friends,
                    ..Guest::default()
                },
            );
            Ok(())
        }))??;
        Ok(Session {
            server: self.clone(),
            name: name.into(),
            pending: vec![],
        })
    }

    /// Consume a bearer ticket exactly once, returning the connected guest.
    pub fn redeem(&self, token: &str) -> Option<String> {
        told(rooms::edit(&self.0, |world| {
            let (id, g) = world
                .guests
                .iter_mut()
                .find(|(_, g)| g.ticket.as_ref().is_some_and(|(t, _)| t == token))?;
            let (_, start) = g.ticket.take()?;
            (start.elapsed() < Duration::from_secs(60)).then(|| id.clone())
        }))
        .ok()?
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // A session can be dropped while its room unwinds. A panic here would end the process.
        let name = &self.name;
        let _ = told(rooms::edit(&self.server.0, |w| w.disconnect(name)));
    }
}

impl LobbyService for Session {
    fn send(&mut self, action: Action) {
        let name = &self.name;
        // These two change nothing, and clients send them all the time: skip the copy.
        let applied = if matches!(action, Action::Refresh | Action::Browse(_)) {
            let mut w = std::panic::AssertUnwindSafe(rooms::lock(&self.server.0));
            told(rooms::contain(move || {
                let w = &mut w;
                w.apply(name, action)
            }))
        } else {
            told(rooms::edit(&self.server.0, |w| w.apply(name, action)))
        };
        match applied.and_then(|answer| answer) {
            Ok(Some(update)) => self.pending.push(update),
            Ok(None) => (),
            Err(message) => self.pending.push(Update::Error(message.into())),
        }
    }
    fn poll(&mut self) -> Vec<Update> {
        let name = &self.name;
        self.pending.push(
            match told(rooms::read(&self.server.0, |w| w.snapshot(name))) {
                Ok(social) => Update::Social(social),
                Err(message) => Update::Error(message.into()),
            },
        );
        std::mem::take(&mut self.pending)
    }
}

impl World {
    fn disconnect(&mut self, name: &str) {
        self.leave(name);
        if let Some(list) = self.guests.remove(name).and_then(|g| g.account_friends) {
            // One slot per disconnected account, even under repeated reconnects.
            if self.retained.len() >= MAX_RETAINED {
                let oldest = self
                    .retained
                    .iter()
                    .min_by_key(|(_, (at, _))| *at)
                    .unwrap()
                    .0
                    .clone();
                self.forget(&oldest);
            }
            self.retained
                .insert(name.to_owned(), (retention_time(), list));
        }
        for g in self.guests.values_mut() {
            g.friends.remove(name);
            g.requests.remove(name);
        }
    }

    fn forget(&mut self, name: &str) {
        // An HTTP result can wait in a channel through a stalled poll. Fail
        // closed for overlapping reads if we no longer have the other list.
        let (_, list) = self.retained.remove(name).unwrap();
        self.forgotten = self.forgotten.max(list.installed);
    }

    fn permits(&self, other: &str, actor: &str, access: Access) -> bool {
        let Some(read) = self.guests[actor].account_friends.as_ref() else {
            return true;
        };
        self.guests
            .get(other)
            .and_then(|g| g.account_friends.as_ref())
            .or_else(|| self.retained.get(other).map(|(_, list)| list))
            .map_or(read.started > self.forgotten, |list| {
                read.started > list.installed
                    || (list.names.contains(actor)
                        && match access {
                            #[cfg(not(target_arch = "wasm32"))]
                            Access::ContactGame { here } => here == list.current_game,
                            Access::SameGame => list.current_game,
                        })
            })
    }
    fn guest(&mut self, id: &str) -> &mut Guest {
        self.guests.get_mut(id).unwrap()
    }
    fn snapshot(&self, id: &str) -> Snapshot {
        let g = &self.guests[id];
        Snapshot {
            friends: g
                .friends
                .iter()
                .map(|f| {
                    let friend = &self.guests[f];
                    let online = self.permits(f, id, Access::SameGame);
                    Friend {
                        account: f.clone(),
                        name: f.clone(),
                        online,
                        advertised_party: friend
                            .party
                            .clone()
                            .filter(|_| online && friend.advertise),
                    }
                })
                .collect(),
            requests: g.requests.iter().cloned().collect(),
            party: g.party.as_ref().map(|p| self.parties[p].clone()),
            invites: g
                .invites
                .iter()
                .map(|(token, invite)| (invite.sender.clone(), token.clone()))
                .collect(),
        }
    }
    fn clear_invitations(&mut self, a: &str, b: &str) {
        for (recipient, sender) in [(a, b), (b, a)] {
            if let Some(guest) = self.guests.get_mut(recipient) {
                guest.invites.retain(|_, invite| invite.sender != sender);
            }
        }
    }

    fn leave(&mut self, id: &str) {
        let Some(key) = self.guest(id).party.take() else {
            return;
        };
        self.guest(id).advertise = false;
        let party = self.parties.get_mut(&key).unwrap();
        party.members.retain(|(m, _)| m != id);
        if party.members.is_empty() {
            self.parties.remove(&key);
        } else if party.leader == id {
            party.leader = party.members[0].0.clone();
        }
        for g in self.guests.values_mut() {
            g.invites.retain(|_, invite| invite.sender != id);
        }
    }
    fn join(&mut self, id: &str, key: String) -> Result<(), &'static str> {
        if self.guests[id].party.is_some() {
            return Err("leave current party first");
        }
        let party = self.parties.get_mut(&key).ok_or("party closed")?;
        if party.members.len() >= 4 {
            return Err("party full");
        }
        party.members.push((id.into(), false));
        let guest = self.guest(id);
        guest.party = Some(key);
        Ok(())
    }
    #[allow(clippy::disallowed_methods)] // Ticket expiry uses server time.
    fn apply(&mut self, id: &str, action: Action) -> Result<Option<Update>, &'static str> {
        let me = &self.guests[id];
        let party = me.party.clone();
        match action {
            Action::Refresh => (),
            Action::Request(to) => {
                if to == id || me.friends.contains(&to) {
                    return Err("invalid request");
                }
                self.guests
                    .get_mut(&to)
                    .ok_or("unknown guest")?
                    .requests
                    .insert(id.into());
            }
            Action::Accept(from) => {
                if !self.guest(id).requests.remove(&from) {
                    return Err("no request");
                }
                self.guest(&from).requests.remove(id);
                self.guest(&from).friends.insert(id.into());
                self.guest(id).friends.insert(from);
            }
            Action::Remove(other) => {
                if !self.guest(id).friends.remove(&other) {
                    return Err("not friends");
                }
                self.guest(&other).friends.remove(id);
                self.clear_invitations(id, &other);
            }
            Action::CreateParty => {
                if party.is_some() {
                    return Err("already in party");
                }
                self.serial += 1;
                let key = self.serial.to_string();
                self.parties.insert(
                    key.clone(),
                    Party {
                        id: key.clone(),
                        leader: id.into(),
                        members: vec![],
                    },
                );
                self.join(id, key)?;
            }
            Action::Advertise(on) => self.guest(id).advertise = on,
            Action::JoinFriend {
                account,
                party: key,
            } => {
                if !me.friends.contains(&account)
                    || !self.permits(&account, id, Access::SameGame)
                    || !self.guests[&account].advertise
                    || self.guests[&account].party.as_ref() != Some(&key)
                {
                    return Err("party unavailable");
                }
                self.join(id, key)?;
                self.guest(id).invites.clear();
            }
            Action::Invite(to) => {
                let key = party.ok_or("no party")?;
                if !me.friends.contains(&to) || !self.permits(&to, id, Access::SameGame) {
                    return Err("not friends");
                }
                self.serial += 1;
                let token = self.serial.to_string();
                let started = me.account_friends.as_ref().map_or(0, |list| list.started);
                let inbox = &mut self.guest(&to).invites;
                inbox.retain(|_, invite| invite.sender != id);
                inbox.insert(
                    token,
                    Invitation {
                        sender: id.into(),
                        party: key,
                        started,
                    },
                );
            }
            Action::Respond { token, accept } => {
                let invitation = self
                    .guest(id)
                    .invites
                    .remove(&token)
                    .ok_or("invalid invitation")?;
                if accept {
                    if !self.permits(&invitation.sender, id, Access::SameGame) {
                        return Err("invalid invitation");
                    }
                    let key = invitation.party.clone();
                    if let Err(error) = self.join(id, key) {
                        // The guest can leave their party, or wait for a place, and accept again.
                        if self.parties.contains_key(&invitation.party) {
                            self.guest(id).invites.insert(token, invitation);
                        }
                        return Err(error);
                    }
                    self.guest(id).invites.clear();
                }
            }
            Action::Ready(ready) => {
                let p = self.parties.get_mut(&party.ok_or("no party")?).unwrap();
                p.members.iter_mut().find(|(m, _)| m == id).unwrap().1 = ready;
            }
            Action::Transfer(to) => {
                let p = self.parties.get_mut(&party.ok_or("no party")?).unwrap();
                if p.leader != id || !p.members.iter().any(|(m, _)| m == &to) {
                    return Err("invalid transfer");
                }
                p.leader = to;
            }
            Action::Leave => self.leave(id),
            Action::Host(listing) => {
                if listing.slots == 0 || listing.filled > listing.slots {
                    return Err("invalid seats");
                }
                self.guest(id).listing = Some(listing);
            }
            Action::Close => self.guest(id).listing = None,
            Action::Browse(protocol) => {
                return Ok(Some(Update::Listings(
                    self.guests
                        .iter()
                        .filter_map(|(name, g)| {
                            g.listing
                                .as_ref()
                                .filter(|l| l.protocol == protocol)
                                .map(|l| (name.clone(), l.clone()))
                        })
                        .collect(),
                )));
            }
            Action::Ticket => {
                let mut bytes = [0; 16];
                getrandom::fill(&mut bytes).map_err(|_| "random source unavailable")?;
                let token = format!("{:032x}", u128::from_le_bytes(bytes));
                self.guest(id).ticket = Some((token.clone(), Instant::now()));
                return Ok(Some(Update::Ticket(token)));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod faults {
    use super::*;

    #[test]
    fn a_fault_in_one_request_leaves_the_lobby_usable() {
        let server = Server::default();
        let mut ann = server.connect("ann").unwrap();
        let mut bo = server.connect("bo").unwrap();
        ann.send(Action::CreateParty);
        // A party that is gone while its member still names it breaks every look at that guest.
        rooms::lock(&server.0).parties.clear();
        assert!(ann.poll().contains(&Update::Error(FAULT.into())));
        ann.send(Action::Ready(true));
        assert!(ann.poll().contains(&Update::Error(FAULT.into())));

        bo.send(Action::CreateParty);
        let updates = bo.poll();
        assert!(
            updates
                .iter()
                .any(|update| matches!(update, Update::Social(s) if s.party.is_some()))
        );
        // Leaving faults as well. It must not end the process or lock the others out.
        drop(ann);
        assert!(server.connect("cy").is_ok());
        assert!(!server.0.is_poisoned());
    }
}
