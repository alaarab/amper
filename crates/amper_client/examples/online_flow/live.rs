//! Two local guests sharing the reference lobby.
use amper_lobby::{Server, Session};
use amper_net::lobby::{Action, LobbyService, Snapshot, Update};

pub struct Guests {
    pub rin: Session,
    pub kai: Session,
}

pub fn social(player: &mut dyn LobbyService) -> Snapshot {
    player
        .poll()
        .into_iter()
        .find_map(|update| match update {
            Update::Social(snapshot) => Some(snapshot),
            _ => None,
        })
        .expect("reference server returns a snapshot on every poll")
}

impl Guests {
    pub fn new() -> Self {
        let server = Server::default();
        let mut rin = server.connect("Rin").unwrap();
        let mut kai = server.connect("Kai").unwrap();
        rin.send(Action::Request("Kai".into()));
        kai.send(Action::Accept("Rin".into()));
        Self { rin, kai }
    }

    pub fn invite(&mut self) {
        self.rin.send(Action::CreateParty);
        self.rin.send(Action::Invite("Kai".into()));
    }

    pub fn respond(&mut self, accept: bool) {
        if let Some((_, token)) = social(&mut self.kai).invites.into_iter().next() {
            self.kai.send(Action::Respond { token, accept });
        }
    }
}

#[cfg(test)]
#[test]
fn invitation_requires_consent() {
    let mut guests = Guests::new();
    guests.invite();
    guests.respond(false);
    assert!(social(&mut guests.kai).party.is_none());
    guests.rin.send(Action::Invite("Kai".into()));
    guests.respond(true);
    assert_eq!(social(&mut guests.kai).party.unwrap().members.len(), 2);
}
