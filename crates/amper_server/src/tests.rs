//! Who may take a seat back before the match has noticed that its connection dropped.
use super::*;
use amper_accounts::{
    Token,
    ticket::{Player, Signer},
};
use amper_core::{Tick, wire::WireCx};
use amper_net::{
    client::{Join, JoinError, JoinState},
    header::Protocol,
    replicate::{Recipient, SequencedInput, Source},
};

#[derive(Default)]
struct Count(Tick);

impl Rules for Count {
    type Config = ();
    type Input = ();
    type Event = ();
    fn new(_: &(), _: u64) -> Self {
        Self::default()
    }
    fn step(&mut self, _: &[()], _: &mut Vec<()>) {
        self.0 += 1;
    }
    fn tick(&self) -> Tick {
        self.0
    }
    fn hash(&self) -> u64 {
        self.0.into()
    }
}

struct Network;

impl Replicate<Count> for Network {
    type Fixed = u32;
    type Unit = ();
    type Effect = ();
    type Input = ();
    type Event = ();
    type Press = ();
    type Request = ();
    fn fill(&mut self, world: &Count, _: Recipient, out: &mut Source<Count, Self>) {
        out.fixed = world.0;
    }
    fn neutral((): ()) {}
    fn input((): (), _: Option<SequencedInput<()>>, _: &[SequencedInput<()>]) {}
}

/// A client that has only dialled, one with a seat, or one the server closed.
enum Client {
    Joining(Box<Join>),
    Seated(u8, Box<dyn Transport>),
    Closed(u16),
}

impl Client {
    fn poll(self) -> Self {
        match self {
            Self::Joining(mut join) => match join.poll() {
                Ok(JoinState::Seat(seat)) => Self::Seated(seat, join.ready().unwrap()),
                Ok(JoinState::Closed(close)) | Err(JoinError::Closed(close)) => {
                    Self::Closed(close.code)
                }
                Ok(_) => Self::Joining(join),
                Err(other) => panic!("{other:?}"),
            },
            Self::Seated(seat, mut transport) => {
                let mut closed = None;
                transport.poll(&mut |event| {
                    if let Received::Closed(close) = event {
                        closed = Some(close.code);
                    }
                });
                closed.map_or(Self::Seated(seat, transport), Self::Closed)
            }
            closed @ Self::Closed(_) => closed,
        }
    }

    /// The seat, or the code the server closed with.
    fn end(&self) -> Result<u8, u16> {
        match self {
            Self::Joining(_) => panic!("no answer"),
            Self::Seated(seat, _) => Ok(*seat),
            Self::Closed(code) => Err(*code),
        }
    }
}

struct Host {
    net: MemServer,
    signer: Signer,
    lobby: Lobby,
    m: ServerMatch<Count, Network, 0, 0>,
}

impl Host {
    fn new(seats: usize) -> Self {
        let signer = Signer::new("test".into(), &[17; 32]).unwrap();
        let policy = ControlPolicy::without_chat(JOIN.join).with_accounts(
            Verifier::new(signer.keys()).for_game("race"),
            Guests::Refuse,
        );
        Self {
            net: MemServer::new(policy),
            signer,
            lobby: Lobby {
                host: SeatHost::new(JOIN, seats),
                owners: vec![None; seats],
                offers: vec![None; seats],
                joins: Vec::new(),
                authenticated: true,
            },
            m: ServerMatch::created(Count::default(), Network, 1, seats),
        }
    }

    /// Dials with a fresh ticket, as a client that has just asked the account service for one.
    fn dial(&mut self, account: i64, session: Option<u8>) -> Client {
        #[allow(clippy::disallowed_methods)]
        // wall-clock: epoch shared with ticket verifier
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let player = Player {
            account,
            username: format!("Player{account}"),
            guest: false,
        };
        let ticket = match session {
            Some(session) => {
                let token = Token::from_bytes([session; 32]);
                self.signer.sign_login(player, "race", now, &token)
            }
            None => self.signer.sign(player, "race", now),
        }
        .unwrap();
        let (_, transport) = self.net.connect();
        let join = Join::new(Box::new(transport), JOIN).with_ticket(ticket);
        Client::Joining(Box::new(join))
    }

    /// Runs both ends until every message in flight has been answered. No time passes, so nothing
    /// here is a connection timing out.
    fn settle<const N: usize>(&mut self, mut clients: [Client; N]) -> [Client; N] {
        let session = SessionConfig::new(Protocol::new(JOIN.version, 1), WireCx::default());
        for _ in 0..8 {
            clients = clients.map(Client::poll);
            self.lobby
                .pump(&mut self.m, &mut self.net, session, Duration::ZERO);
        }
        clients.map(Client::poll)
    }

    fn seated(&self) -> usize {
        self.m.connections().count()
    }
}

#[test]
fn a_dropped_player_takes_their_seat_back_at_once() {
    let mut host = Host::new(2);
    let (other, first) = (host.dial(1, Some(1)), host.dial(2, Some(2)));
    let [other, first] = host.settle([other, first]);
    assert_eq!((other.end(), first.end()), (Ok(0), Ok(1)));

    let again = host.dial(2, Some(2));
    let [other, first, again] = host.settle([other, first, again]);
    assert_eq!(again.end(), Ok(1));
    assert_eq!(first.end(), Err(close_code::REPLACED));
    assert_eq!(other.end(), Ok(0), "the other player plays on");
    assert_eq!(host.seated(), 2);
}

#[test]
fn the_same_account_from_another_sign_in_does_not_take_the_seat() {
    let mut host = Host::new(2);
    let first = host.dial(1, Some(1));
    let [first] = host.settle([first]);
    // Another device, and a ticket that names no sign-in.
    let (device, unnamed) = (host.dial(1, Some(9)), host.dial(1, None));
    let [first, device, unnamed] = host.settle([first, device, unnamed]);
    assert_eq!(first.end(), Ok(0));
    assert_eq!(device.end(), Err(close_code::REFUSED));
    assert_eq!(unnamed.end(), Err(close_code::REFUSED));

    // The sign-in alone is no proof either: it belongs to one account.
    let stranger = host.dial(2, Some(1));
    let [first, stranger] = host.settle([first, stranger]);
    assert_eq!((first.end(), stranger.end()), (Ok(0), Ok(1)));
}

#[test]
fn tickets_that_name_no_sign_in_never_match_each_other() {
    let mut host = Host::new(2);
    let first = host.dial(1, None);
    let [first] = host.settle([first]);
    let again = host.dial(1, None);
    let [first, again] = host.settle([first, again]);
    assert_eq!(first.end(), Ok(0));
    assert_eq!(again.end(), Err(close_code::REFUSED));
}

#[test]
fn two_connections_of_one_sign_in_arriving_together_leave_one_in_the_seat() {
    let mut host = Host::new(2);
    let both = [host.dial(1, Some(1)), host.dial(1, Some(1))];
    let ends = host.settle(both).map(|client| client.end());
    assert_eq!(ends, [Err(close_code::REPLACED), Ok(0)]);
    assert_eq!(host.seated(), 1);
    assert_eq!(host.lobby.available(&host.m), Some(1), "one seat is left");
}

#[test]
fn two_sign_ins_of_one_account_arriving_together_leave_the_first_in_the_seat() {
    let mut host = Host::new(2);
    let both = [host.dial(1, Some(1)), host.dial(1, Some(2))];
    let ends = host.settle(both).map(|client| client.end());
    assert_eq!(ends, [Ok(0), Err(close_code::REFUSED)]);
    assert_eq!(host.seated(), 1);
}

#[test]
fn the_old_connection_and_its_return_arriving_together_leave_the_return_in_the_seat() {
    let mut host = Host::new(1);
    let mut first = host.dial(1, Some(1));
    // The first has its seat offered and sends Ready in the same poll as the second's Join.
    let session = SessionConfig::new(Protocol::new(JOIN.version, 1), WireCx::default());
    while !matches!(first, Client::Seated(..)) {
        first = first.poll();
        host.lobby
            .pump(&mut host.m, &mut host.net, session, Duration::ZERO);
    }
    let again = host.dial(1, Some(1));
    let [first, again] = host.settle([first, again]);
    assert_eq!(first.end(), Err(close_code::REPLACED));
    assert_eq!(again.end(), Ok(0));
    assert_eq!(host.seated(), 1);
}
