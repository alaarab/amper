use super::*;
use amper_accounts::friends::{Query, Reply};
use amper_net::lobby::*;
use amper_net::server::rooms;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use tokio::time::Instant;

const TIMEOUT: Duration = Duration::from_secs(5);
const RETENTION: Duration = Duration::from_secs(TIMEOUT.as_secs() + 1);

impl Server {
    pub(super) fn expire_lists(&self, now: std::time::Instant) {
        let mut world = rooms::lock(&self.0);
        let expired: Vec<_> = world
            .retained
            .iter()
            .filter(|(_, (at, _))| now.duration_since(*at) >= RETENTION)
            .map(|(name, _)| name.clone())
            .collect();
        for name in expired {
            world.forget(&name);
        }
    }

    fn account_serial(&self) -> u64 {
        let mut world = rooms::lock(&self.0);
        world.account_serial += 1;
        world.account_serial
    }
}

const PROBE_INTERVAL: Duration = Duration::from_secs(300);

// Allow six JSON bytes per input byte for a 16-byte name and 128-byte
// game, plus 160 bytes for keys, status and id. Reserve another KiB for
// the session, code, error and envelope. The client timeout includes EOF.
const CONTACTS: usize = 500;
const BODY_LIMIT: usize = 1024 + CONTACTS * 1024;

async fn read_reply(mut response: reqwest::Response) -> Result<Reply, &'static str> {
    const INVALID: &str = "Invalid account response";
    if response
        .content_length()
        .is_some_and(|n| n > BODY_LIMIT as u64)
    {
        return Err(INVALID);
    }
    let mut body = Vec::new();
    loop {
        let Some(chunk) = response.chunk().await.map_err(|_| INVALID)? else {
            break;
        };
        if chunk.len() > BODY_LIMIT - body.len() {
            return Err(INVALID);
        }
        body.extend_from_slice(&chunk);
    }
    let reply: Reply = serde_json::from_slice(&body).map_err(|_| INVALID)?;
    if reply.list.contacts.len() > CONTACTS {
        return Err(INVALID);
    }
    Ok(reply)
}

pub(super) struct Relay {
    pub(super) game: String,
    url: String,
    relay_key: String,
    http: reqwest::Client,
    pub(super) supported: bool,
    probe: Option<mpsc::Receiver<bool>>,
    missing_route: Arc<AtomicBool>,
    checked: Instant,
    runtime: Option<tokio::runtime::Runtime>,
}
impl Drop for Relay {
    fn drop(&mut self) {
        if let Some(rt) = self.runtime.take() {
            rt.shutdown_background()
        }
    }
}
impl Relay {
    pub(super) fn new(
        game: String,
        origin: &str,
        relay_key: String,
        ca: Option<&[u8]>,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        if relay_key.len() < 32 {
            return Err("invalid lobby credential".into());
        }
        let origin = reqwest::Url::parse(origin)?;
        if origin.scheme() != "https"
            || origin.path() != "/"
            || origin.query().is_some()
            || origin.fragment().is_some()
            || origin.password().is_some()
            || !origin.username().is_empty()
        {
            return Err("expected HTTPS account origin".into());
        }
        let mut builder = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none());
        if let Some(pem) = ca {
            builder = builder
                .tls_built_in_root_certs(false)
                .add_root_certificate(reqwest::Certificate::from_pem(pem)?);
        }
        let mut relay = Self {
            supported: true,
            probe: None,
            missing_route: Arc::default(),
            checked: Instant::now(),
            game,
            relay_key,
            url: origin.join("v1/friends")?.to_string(),
            http: builder.build()?,
            runtime: Some(
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()?,
            ),
        };
        relay.probe();
        Ok(relay)
    }

    // A deliberately incomplete POST exercises method routing without a real
    // ticket, secret, presence update or lookup. Never downgrade on an outage.
    fn probe(&mut self) {
        let request = self.http.post(&self.url).json(&serde_json::json!({}));
        let (tx, rx) = mpsc::channel();
        self.probe = Some(rx);
        self.checked = Instant::now();
        self.runtime
            .as_ref()
            .expect("live relay")
            .spawn(async move {
                let supported = match request.send().await {
                    Ok(response) => !matches!(response.status().as_u16(), 404 | 405),
                    Err(_) => true,
                };
                let _ = tx.send(supported);
            });
    }

    // Keep one social mode for the entire connected group. Switching a live
    // World could expose shared state to the unauthorised local action path.
    pub(super) fn ready_to_admit(&mut self) -> bool {
        if self.probe.is_none() && self.checked.elapsed() >= PROBE_INTERVAL {
            self.probe();
        }
        if let Some(rx) = &self.probe {
            self.supported = match rx.try_recv() {
                Ok(supported) => supported,
                Err(mpsc::TryRecvError::Empty) if self.checked.elapsed() < TIMEOUT => return false,
                Err(_) => true,
            };
            self.probe = None;
        }
        true
    }

    fn start(&self, peer: &mut Peer, change: Change, local: Option<Action>, detailed: bool) {
        let removal = removal_target(&change);
        let query = Query {
            relay_key: self.relay_key.clone(),
            game: self.game.clone(),
            credential: peer.credential.clone(),
            change,
        };
        let request = self.http.post(&self.url).json(&query);
        let (tx, rx) = mpsc::channel();
        let missing_route = self.missing_route.clone();
        peer.waiting = Some(Waiting {
            removal,
            started: peer.session.server.account_serial(),
            rx,
            local,
            detailed,
        });
        self.runtime
            .as_ref()
            .expect("live relay")
            .spawn(async move {
                let result = async {
                    let response = request
                        .send()
                        .await
                        .map_err(|_| "Account service unavailable")?;
                    match response.status().as_u16() {
                        200 => {
                            let reply = read_reply(response).await?;
                            missing_route.store(false, Ordering::Relaxed);
                            Ok(reply)
                        }
                        status @ (404 | 405) => {
                            if !missing_route.swap(true, Ordering::Relaxed) {
                                eprintln!("The account service does not have shared friends (POST /v1/friends returned HTTP {status}). Check proxy routing and upgrade the account service.");
                            }
                            Err("Account service unavailable")
                        }
                        429 => Err("Too many requests. Try again in a minute."),
                        401 => Err("Reconnect with a new play ticket."),
                        _ => Err("Account service unavailable"),
                    }
                }
                .await;
                let _ = tx.send(result);
            });
    }
}

pub(super) fn local_action(bytes: &[u8]) -> Option<Action> {
    match serde_json::from_slice(bytes).ok()? {
        Action::Refresh
        | Action::Request(_)
        | Action::Accept(_)
        | Action::Remove(_)
        | Action::JoinFriend { .. }
        | Action::Invite(_)
        | Action::Respond { .. } => None,
        action => Some(action),
    }
}

pub(super) struct AccountAction {
    change: Change,
    local: Option<Action>,
    detailed: bool,
}

fn removal_target(change: &Change) -> Option<i64> {
    match change {
        Change::Remove(id) | Change::Block(id) => Some(*id),
        _ => None,
    }
}

pub(super) struct Waiting {
    removal: Option<i64>,
    started: u64,
    rx: mpsc::Receiver<Result<Reply, &'static str>>,
    local: Option<Action>,
    detailed: bool,
}

impl Peer {
    fn refused(&mut self, message: &str) -> Option<Vec<u8>> {
        self.session.pending.push(Update::Error(message.into()));
        self.independent(None)
    }

    pub(super) fn dispatch(&mut self, relay: &Relay, bytes: &[u8]) -> Option<Vec<u8>> {
        let (change, local, detailed) =
            if let Ok(SocialRequest::FriendsV1(change)) = serde_json::from_slice(bytes) {
                (change, None, true)
            } else {
                let (change, local) = match serde_json::from_slice::<Action>(bytes).ok()? {
                    Action::Request(name) => {
                        // Decimal IDs are not lookup keys. Never consult the live roster.
                        let target = name.trim().trim_start_matches(['+', '-']);
                        if target.bytes().all(|b| b.is_ascii_digit()) {
                            return self.refused("unknown guest");
                        }
                        (Change::Request(name), None)
                    }
                    Action::Accept(id) => {
                        let Ok(id) = id.parse() else {
                            return self.refused("no request");
                        };
                        (Change::Accept(id), None)
                    }
                    Action::Remove(id) => {
                        let Ok(id) = id.parse() else {
                            return self.refused("not friends");
                        };
                        (Change::Remove(id), None)
                    }
                    action @ (Action::Refresh
                    | Action::JoinFriend { .. }
                    | Action::Invite(_)
                    | Action::Respond { .. }) => (Change::Refresh, Some(action)),
                    action => return self.independent(Some(action)),
                };
                (change, local, false)
            };
        // NEXT may have released a held reply earlier in this poll.
        // Always select the oldest action, even when the relay is idle.
        if self.queue.len() <= 8 {
            self.queue.push_back(AccountAction {
                change,
                local,
                detailed,
            });
        }
        self.start_next(relay);
        None
    }

    pub(super) fn start_next(&mut self, relay: &Relay) {
        if self.waiting.is_none()
            && self.held.is_none()
            && self.pending.is_empty()
            && let Some(action) = self.queue.pop_front()
        {
            relay.start(self, action.change, action.local, action.detailed);
        }
    }

    pub(super) fn independent(&mut self, action: Option<Action>) -> Option<Vec<u8>> {
        let (snapshot, mut updates) = self.session.local_snapshot(action);
        updates.push(Update::Social(snapshot));
        self.pending = legacy(updates).ok()?.into();
        Some(chunk(&mut self.pending))
    }

    fn receive(&mut self) -> Option<Result<Reply, &'static str>> {
        match self.waiting.as_ref()?.rx.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(_) => Some(Err("Account service unavailable")),
        }
    }

    fn finish(&mut self, game: &str, result: Result<Reply, &'static str>) -> Option<Vec<u8>> {
        let Waiting {
            local, detailed, ..
        } = self.waiting.take()?;
        match result {
            Err(message) if detailed => {
                serde_json::to_vec(&SocialReply::UnavailableV1(message.into()))
            }
            Err(message) => {
                // Hide unverified presence and invitations without consuming them.
                // Never suppress mutation failures. A legacy refresh only needs
                // one notification per outage, followed by ordinary snapshots.
                let refresh = matches!(local, Some(Action::Refresh));
                let (snapshot, mut updates) = self.session.local_snapshot(local);
                let outage = message == "Account service unavailable";
                if !outage || !refresh || !self.outage {
                    updates.push(Update::Error(message.into()));
                }
                self.outage |= outage;
                updates.push(Update::Social(snapshot));
                legacy(updates)
            }
            Ok(Reply {
                session,
                mut list,
                current_game,
            }) => {
                self.outage = false;
                self.credential = session;
                let (snapshot, mut updates) =
                    self.session
                        .shared_snapshot(game, current_game, &mut list, local);
                if detailed {
                    serde_json::to_vec(&SocialReply::FriendsV1(list, snapshot))
                } else {
                    if let Some(message) = list.error {
                        updates.push(Update::Error(message))
                    }
                    updates.push(Update::Social(snapshot));
                    legacy(updates)
                }
            }
        }
        .ok()
    }
}

// Install every ready list before any action in this poll. Connection IDs
// must not give a stale join priority over the other player's removal.
pub(super) fn complete(peers: &mut BTreeMap<u64, Peer>, game: &str) {
    let mut ready = Vec::new();
    for peer in peers.values_mut() {
        if let Some(result) = peer.receive() {
            if let Ok(reply) = &result {
                let waiting = peer.waiting.as_ref().unwrap();
                peer.session
                    .install_list(reply, waiting.started, waiting.removal);
            }
            ready.push((peer, result));
        }
    }
    for (peer, result) in ready {
        debug_assert!(peer.held.is_none());
        peer.held = peer.finish(game, result);
    }
}

// Old serde clients ignore unknown snapshot fields. New clients can inspect
// Ready before sending any action an older lobby would reject.
fn legacy(updates: Vec<Update>) -> serde_json::Result<Vec<u8>> {
    let mut values = serde_json::to_value(updates)?;
    if let Some(snapshot) = values
        .as_array_mut()
        .and_then(|v| v.last_mut())
        .and_then(|u| u.get_mut("Social"))
    {
        snapshot["friends_v1"] = true.into();
    }
    serde_json::to_vec(&values)
}

impl Session {
    fn local_snapshot(&mut self, local: Option<Action>) -> (Snapshot, Vec<Update>) {
        if let Some(action) = local
            && !matches!(
                action,
                Action::Respond { .. } | Action::JoinFriend { .. } | Action::Invite(_)
            )
        {
            self.send(action);
        }
        let name = &self.name;
        let party = crate::told(rooms::read(&self.server.0, |world| {
            let party = world.guests[name].party.as_ref();
            party.map(|p| world.parties[p].clone())
        }))
        .unwrap_or_else(|message| {
            self.pending.push(Update::Error(message.into()));
            None
        });
        (
            Snapshot {
                party,
                friends: vec![],
                requests: vec![],
                invites: vec![],
            },
            std::mem::take(&mut self.pending),
        )
    }

    fn install_list(&self, reply: &Reply, started: u64, removal: Option<i64>) {
        let list = &reply.list;
        let installed = self.server.account_serial();
        let mut world = rooms::lock(&self.server.0);
        // Nothing after this can panic, so the list is never half installed.
        if !world.guests.contains_key(&self.name) {
            return;
        }
        let names: std::collections::BTreeSet<_> = list
            .contacts
            .iter()
            .filter(|c| c.status == Status::Friends)
            .map(|c| c.account.to_string())
            .collect();
        if let Some(previous) = world.guest(&self.name).account_friends.take() {
            for id in previous.names.difference(&names) {
                if let Some(other) = world.guests.get_mut(id) {
                    other.invites.retain(|_, invite| invite.sender != self.name);
                }
            }
        }
        // A committed mutation is conclusive even when its request
        // started before the invitation or this is the first list.
        if list.error.is_none()
            && let Some(id) = removal
        {
            world.clear_invitations(&self.name, &id.to_string());
        }
        let me = world.guest(&self.name);
        me.invites
            .retain(|_, invite| started <= invite.started || names.contains(&invite.sender));
        me.account_friends = Some(crate::Membership {
            current_game: reply.current_game,
            names,
            started,
            installed,
        });
    }

    fn shared_snapshot(
        &mut self,
        game: &str,
        current_game: bool,
        list: &mut List,
        local: Option<Action>,
    ) -> (Snapshot, Vec<Update>) {
        let name = &self.name;
        // Older clients send a refresh as an action. It changes nothing.
        let local = local.filter(|action| !matches!(action, Action::Refresh));
        let result = if local.is_some() {
            let list = std::panic::AssertUnwindSafe(list);
            rooms::edit(&self.server.0, move |world| {
                let list = list;
                Self::shared(world, name, game, current_game, list.0, local)
            })
        } else {
            // Every client refreshes all the time, so this does not copy the lobby. It replaces
            // the guest's own friends, then trims their invitations: whole at every step.
            let mut world = rooms::lock(&self.server.0);
            let state = std::panic::AssertUnwindSafe((&mut *world, list));
            rooms::contain(move || {
                let state = state;
                let (world, list) = state.0;
                Self::shared(world, name, game, current_game, list, None)
            })
        };
        crate::told(result).unwrap_or_else(|message| {
            (
                Snapshot {
                    friends: vec![],
                    invites: vec![],
                    requests: vec![],
                    party: None,
                },
                vec![Update::Error(message.into())],
            )
        })
    }

    fn shared(
        world: &mut crate::World,
        name: &str,
        game: &str,
        current_game: bool,
        list: &mut List,
        local: Option<Action>,
    ) -> (Snapshot, Vec<Update>) {
        // The detailed envelope also exposes presence via Contact::game.
        for c in &mut list.contacts {
            let Some(reported) = c.game.as_deref() else {
                continue;
            };
            if !world.permits(
                &c.account.to_string(),
                name,
                crate::Access::ContactGame {
                    here: reported == game,
                },
            ) {
                c.game = None;
            }
        }
        let local_ids = list
            .contacts
            .iter()
            .filter(|c| {
                current_game && c.status == Status::Friends && c.game.as_deref() == Some(game)
            })
            .map(|c| c.account.to_string())
            .filter(|id| {
                world.guests.contains_key(id) && world.permits(id, name, crate::Access::SameGame)
            })
            .collect();
        let me = world.guest(name);
        me.friends = local_ids;
        if current_game {
            let started = me.account_friends.as_ref().unwrap().started;
            me.invites.retain(|_, invite| {
                started <= invite.started || me.friends.contains(&invite.sender)
            });
        } else if matches!(local, Some(Action::Respond { .. })) {
            return (
                Snapshot {
                    friends: vec![],
                    invites: vec![],
                    requests: vec![],
                    party: world.snapshot(name).party,
                },
                vec![Update::Error("Switch to your active game.".into())],
            );
        }
        let mut updates = vec![];
        if let Some(action) = local {
            match world.apply(name, action) {
                Ok(Some(update)) => updates.push(update),
                Err(message) => updates.push(Update::Error(message.into())),
                _ => {}
            }
        }
        let mut snapshot = world.snapshot(name);
        if !current_game {
            snapshot.invites.clear();
        }
        for friend in &mut snapshot.friends {
            if friend
                .advertised_party
                .as_ref()
                .is_some_and(|id| world.parties[id].members.len() >= 4)
            {
                friend.advertised_party = None;
            }
        }
        let mut parties: BTreeMap<_, _> = snapshot
            .friends
            .drain(..)
            .filter_map(|friend| friend.advertised_party.map(|party| (friend.account, party)))
            .collect();
        for c in &list.contacts {
            let account = c.account.to_string();
            match c.status {
                Status::Incoming => snapshot.requests.push(account),
                Status::Friends => snapshot.friends.push(Friend {
                    advertised_party: parties.remove(&account),
                    account: account.clone(),
                    name: c.name.clone(),
                    online: world.guests[name].friends.contains(&account),
                }),
                _ => {}
            }
        }
        (snapshot, updates)
    }
}

#[test]
fn outage_hides_invitations_without_redeeming_or_losing_them() {
    let server = crate::Server::default();
    let mut a = server.connect("a").unwrap();
    let mut b = server.connect("b").unwrap();
    a.send(Action::Request("b".into()));
    b.send(Action::Accept("a".into()));
    a.send(Action::CreateParty);
    a.send(Action::Invite("b".into()));
    let token = server.0.lock().unwrap().guests["b"]
        .invites
        .keys()
        .next()
        .unwrap()
        .clone();
    let (hidden, _) = b.local_snapshot(Some(Action::Respond {
        token: token.clone(),
        accept: true,
    }));
    assert!(hidden.invites.is_empty() && hidden.party.is_none());
    b.send(Action::Respond {
        token,
        accept: true,
    });
    assert!(matches!(b.poll().last(),Some(Update::Social(s)) if s.party.is_some()));
}

#[cfg(test)]
mod ordering;
