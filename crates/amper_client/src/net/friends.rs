//! Use with Screens::load_shared and the authenticated lobby control channel.
use crate::ui::{
    Ui,
    online::{FriendRow, Screens},
};
use amper_net::lobby::{Action, Change, Contact, SocialReply, SocialRequest, Status};

#[derive(Clone)]
enum Command {
    Social(Change),
    Local(Action),
}
impl Command {
    fn encode(&self) -> Vec<u8> {
        match self {
            Self::Social(change) => serde_json::to_vec(&SocialRequest::FriendsV1(change.clone())),
            Self::Local(action) => serde_json::to_vec(action),
        }
        .expect("lobby actions serialize")
    }
}

struct Row {
    account: i64,
    name: String,
    presence: String,
    actions: Vec<(&'static str, Command)>,
}
impl Row {
    fn new(
        contact: Contact,
        game: &str,
        party: Option<String>,
        can_invite: bool,
        invite: Option<String>,
    ) -> Self {
        let Contact {
            account: id,
            name,
            status,
            game: playing,
        } = contact;
        let mut actions = vec![];
        let presence = match status {
            Status::Friends => {
                if let Some(token) = invite {
                    for (label, accept) in [("Accept", true), ("Decline", false)] {
                        actions.push((
                            label,
                            Command::Local(Action::Respond {
                                token: token.clone(),
                                accept,
                            }),
                        ));
                    }
                    actions.push(("Block", Command::Social(Change::Block(id))));
                    return Self {
                        account: id,
                        name,
                        presence: "Party invitation".into(),
                        actions,
                    };
                }
                if playing.as_deref() == Some(game) {
                    let account = id.to_string();
                    if let Some(party) = party {
                        actions.push((
                            "Join",
                            Command::Local(Action::JoinFriend { account, party }),
                        ));
                    } else if can_invite {
                        actions.push(("Invite", Command::Local(Action::Invite(account))));
                    }
                }
                actions.push(("Remove", Command::Social(Change::Remove(id))));
                playing.map_or_else(|| "Offline".into(), |title| format!("In {title}"))
            }
            Status::Incoming => {
                actions.push(("Accept", Command::Social(Change::Accept(id))));
                actions.push(("Decline", Command::Social(Change::Decline(id))));
                "Friend request".into()
            }
            Status::Sent => {
                actions.push(("Cancel", Command::Social(Change::Cancel(id))));
                "Request sent".into()
            }
            Status::Blocked => {
                actions.push(("Unblock", Command::Social(Change::Unblock(id))));
                "Blocked".into()
            }
        };
        if status != Status::Blocked {
            actions.push(("Block", Command::Social(Change::Block(id))))
        }
        Self {
            account: id,
            name,
            presence,
            actions,
        }
    }
}

/// Keeps button indices aligned with the most recently displayed account list.
#[derive(Default)]
pub struct Friends {
    rows: Vec<Row>,
    adding: bool,
    revision: u64,
    confirmation: Option<(i64, Vec<u8>)>,
    stale: bool,
    code: String,
}
impl Friends {
    /// Request the current list and renew game presence every 30 seconds.
    pub fn refresh() -> Vec<u8> {
        Command::Social(Change::Refresh).encode()
    }

    /// Render one reassembled social response. Use the same game ID as the lobby.
    pub fn show(&mut self, screens: &Screens, ui: &mut Ui, game: &str, reply: SocialReply) {
        self.revision = self.revision.wrapping_add(1);
        self.confirmation = None;
        self.stale = false;
        let adding = std::mem::take(&mut self.adding);
        let (list, snapshot) = match reply {
            SocialReply::FriendsV1(list, snapshot) => (list, snapshot),
            SocialReply::UnavailableV1(message) => {
                self.stale = true;
                for i in 0..self.rows.len() {
                    screens.friend_buttons(ui, i, [""; 3]);
                }
                screens.social_message(ui, &format!("{}\nStale list. {message}", self.code));
                return;
            }
        };
        if adding && list.error.is_none() {
            screens.clear_friend_target(ui);
        }
        let in_party = snapshot.party.is_some();
        let mut local: std::collections::BTreeMap<_, _> = snapshot
            .friends
            .into_iter()
            .filter(|friend| friend.online)
            .map(|friend| (friend.account, friend.advertised_party))
            .collect();
        let mut invites: std::collections::BTreeMap<_, _> = snapshot.invites.into_iter().collect();
        self.rows = list
            .contacts
            .into_iter()
            .map(|contact| {
                let id = contact.account.to_string();
                let available = local.remove(&id);
                let can_invite = available.is_some()
                    && snapshot.party.as_ref().is_some_and(|p| {
                        p.members.len() < 4 && !p.members.iter().any(|(member, _)| member == &id)
                    });
                let party = available.flatten().filter(|_| !in_party);
                let invite = invites.remove(&id).filter(|_| !in_party);
                Row::new(contact, game, party, can_invite, invite)
            })
            .collect();
        screens.friends(
            ui,
            &self
                .rows
                .iter()
                .map(|r| FriendRow {
                    id: r.account as u64,
                    name: &r.name,
                    presence: &r.presence,
                })
                .collect::<Vec<_>>(),
        );
        let note = list.error.as_deref().unwrap_or(if self.rows.is_empty() {
            "Add your first friend."
        } else if self.rows.len() > 2 {
            "Scroll for more."
        } else {
            ""
        });
        self.code = list.code;
        screens.social_message(ui, &format!("Your code  {}\n{note}", self.code));
        for (i, row) in self.rows.iter().enumerate() {
            screens.friend_buttons(
                ui,
                i,
                std::array::from_fn(|n| row.actions.get(n).map_or("", |a| a.0)),
            );
        }
    }

    /// Capture before processing a batch of input. Discard the batch if a reply
    /// changes this revision before dispatch.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Translate a Social action name and list index to one control frame.
    /// Join, Invite and both party invitation responses return regular lobby updates.
    /// Declining a friend request needs confirmation and returns SocialReply.
    /// Declining a party invitation takes one activation.
    pub fn action(
        &mut self,
        screens: &Screens,
        ui: &mut Ui,
        revision: u64,
        name: &str,
        index: Option<usize>,
    ) -> Option<Vec<u8>> {
        if revision != self.revision || self.stale {
            return None;
        }
        if name == "online.add" {
            self.confirmation = None;
            if self.adding {
                return None;
            }
            let target = screens.friend_target(ui);
            if target.is_empty() || target.len() > 64 {
                screens.social_message(ui, "Enter a display name or #code.");
                return None;
            }
            self.adding = true;
            return Some(Command::Social(Change::Request(target)).encode());
        }
        let n = ["online.first", "online.second", "online.third"]
            .iter()
            .position(|&key| key == name)?;
        let row = self.rows.get(index?)?;
        let (label, command) = row.actions.get(n)?;
        let bytes = command.encode();
        let previous = self.confirmation.take();
        if matches!(
            command,
            Command::Social(
                Change::Remove(_) | Change::Block(_) | Change::Decline(_) | Change::Cancel(_)
            )
        ) && !previous.is_some_and(|(id, frame)| id == row.account && frame == bytes)
        {
            self.confirmation = Some((row.account, bytes));
            screens.social_message(
                ui,
                &format!("{label} {}? Press again to confirm.", row.name),
            );
            return None;
        }
        Some(bytes)
    }
}

#[test]
fn shared_social_controls() {
    use crate::ui::{
        Kind, UiInput, UiScale,
        online::{DUSK, Page},
    };
    use amper_net::lobby::{Friend, List, Snapshot};
    let mut ui = Ui::default();
    ui.set_scale_policy(UiScale::Auto);
    let screens = Screens::load_shared(&mut ui, DUSK).unwrap();
    let page = screens.screen(Page::Social);
    ui.push(page);
    let mut friends = Friends::default();
    let field = ui.model().declare("online.target", Kind::Text);
    ui.model().set_text(field, " #AA11223344 ");
    let bytes = friends
        .action(&screens, &mut ui, friends.revision(), "online.add", None)
        .unwrap();
    let SocialRequest::FriendsV1(change) = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(change, Change::Request("#AA11223344".into()));
    for (game, expected) in [("Two", "Remove"), ("One", "Join")] {
        let list = List {
            code: "#123456ABCD".into(),
            contacts: vec![Contact {
                account: 1,
                name: "River".into(),
                game: Some(game.into()),
                status: Status::Friends,
            }],
            error: None,
        };
        let snapshot = Snapshot {
            friends: vec![Friend {
                account: "1".into(),
                name: "River".into(),
                online: true,
                advertised_party: Some("2".into()),
            }],
            party: None,
            requests: vec![],
            invites: vec![],
        };
        friends.show(
            &screens,
            &mut ui,
            "One",
            SocialReply::FriendsV1(list, snapshot),
        );
        assert_eq!(friends.rows[0].actions[0].0, expected);
        ui.layout([390, 844]);
        let rect = ui.node_rect(ui.node(page, "first").unwrap()).unwrap();
        ui.input(UiInput::Pointer(rect.center()));
        ui.input(UiInput::Press);
        ui.input(UiInput::Release);
        let action = ui.actions().last().unwrap();
        assert_eq!(ui.action_name(action.name), Some("online.first"));
        assert_eq!(action.index, Some(0));
        let revision = friends.revision();
        assert!(
            friends
                .action(&screens, &mut ui, revision - 1, "online.first", Some(0))
                .is_none()
        );
        if expected == "Remove" {
            assert!(
                friends
                    .action(&screens, &mut ui, revision, "online.first", Some(0))
                    .is_none()
            );
            let confirm = friends
                .action(&screens, &mut ui, revision, "online.first", Some(0))
                .unwrap();
            let SocialRequest::FriendsV1(change) = serde_json::from_slice(&confirm).unwrap();
            assert_eq!(change, Change::Remove(1));
        }
    }
}

#[test]
fn respond_to_party_invite() {
    let contact = Contact {
        account: 2,
        name: "Lake".into(),
        game: Some("One".into()),
        status: Status::Friends,
    };
    let row = Row::new(contact, "One", None, false, Some("reply".into()));
    for (n, accept) in [true, false].into_iter().enumerate() {
        assert_eq!(
            serde_json::from_slice::<Action>(&row.actions[n].1.encode()).unwrap(),
            Action::Respond {
                token: "reply".into(),
                accept
            }
        );
    }
}
