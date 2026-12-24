//! Party flow. The game owns authentication, social data, matchmaking and IO.
//!
//! ```
//! use amper_net::flow::Code;
//! assert_eq!(Code::query("?join=ab23").unwrap().text(), "AB23");
//! assert!(Code::query("join=AB23&join=CD45").is_none());
//! ```
use crate::{
    client::{JoinError, JoinProgress},
    status::Compatibility,
    transport::{Close, DialFailure, close_code::*},
};
use std::time::Duration;

/// Public room identifier. Codes use 4–6 characters from `23456789ABCDEFGHJKMNPQRSTUVWXYZ`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Code([u8; 6], u8);

impl Code {
    const ALPHABET: &'static [u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";

    /// Encode an ID below `31^6` as six digits, returning `None` on overflow.
    /// Allocate unique ids on the room service. Codes are public, never credentials.
    pub fn from_id(mut id: u32) -> Option<Self> {
        let mut bytes = [0; 6];
        let radix = Self::ALPHABET.len() as u32;
        for b in bytes.iter_mut().rev() {
            *b = Self::ALPHABET[(id % radix) as usize];
            id /= radix;
        }
        (id == 0).then_some(Self(bytes, 6))
    }

    /// Trim whitespace, fold ASCII letters to uppercase and reject invalid lengths or characters.
    pub fn parse(input: &str) -> Option<Self> {
        let input = input.trim().as_bytes();
        if !(4..=6).contains(&input.len()) {
            return None;
        }
        let mut bytes = [0; 6];
        let code = &mut bytes[..input.len()];
        code.copy_from_slice(input);
        code.make_ascii_uppercase();
        code.iter()
            .all(|b| Self::ALPHABET.contains(b))
            .then_some(Self(bytes, input.len() as u8))
    }

    /// Borrow the uppercase code without padding.
    pub fn text(&self) -> &str {
        std::str::from_utf8(&self.0[..usize::from(self.1)]).expect("ASCII code")
    }

    /// Read exactly one literal `join=` parameter, with optional leading `?`. Values must be
    /// unpadded and are not URL-decoded.
    pub fn query(search: &str) -> Option<Self> {
        Self::one_invite(
            search
                .strip_prefix('?')
                .unwrap_or(search)
                .split('&')
                .filter_map(|p| p.strip_prefix("join=")),
        )
    }

    fn one_invite<'a>(mut values: impl Iterator<Item = &'a str>) -> Option<Self> {
        let value = values.next()?;
        if values.next().is_some() || value.trim() != value {
            return None;
        }
        Self::parse(value)
    }

    /// Read one unpadded `--join=CODE` argument. Missing, duplicate or invalid codes yield
    /// `None`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn invite() -> Option<Self> {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        Self::one_invite(
            args.iter()
                .filter_map(|a| a.to_str()?.strip_prefix("--join=")),
        )
    }

    /// Read the invite from the current browser query string using [Self::query].
    #[cfg(all(target_arch = "wasm32", feature = "client-web"))]
    pub fn invite() -> Option<Self> {
        Self::query(&web_sys::window()?.location().search().ok()?)
    }
}

/// What a player reads when a server or lobby has no place left.
pub const SERVER_FULL: &str = "The server is full. Please try again in a moment.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Suggested response to a join result.
pub enum Action {
    /// Successful compatibility check only.
    Continue,
    /// Repeat the failed operation.
    Retry,
    /// Install a compatible version.
    Update,
    /// Return to the previous menu.
    Back,
    /// Authenticate again.
    SignIn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Outcome reported by the connection or account adapter.
pub enum Failure {
    /// Transport closed with the supplied reason.
    Closed(Close),
    /// Could not open the transport.
    Dial(DialFailure),
    /// The join protocol failed.
    Handshake(JoinError),
    /// The pre-seat buffer filled.
    HandshakeFull,
    /// Server compatibility result, including success.
    Version(Compatibility),
    /// Authentication needs attention.
    Account,
    /// Required content failed to load.
    Assets,
    /// Room code failed validation.
    InvalidCode,
    /// The server missed the response deadline.
    Timeout,
}

/// Mode-owned check for a reserved match seat. Unknown or stale seats must return false.
pub trait SeatPolicy {
    /// Can this player resume this match now?
    fn can_resume(&self) -> bool;
}

/// Conservative policy for modes without seat reservations.
pub struct NoReservation;

impl SeatPolicy for NoReservation {
    fn can_resume(&self) -> bool {
        false
    }
}

/// Stable keys for player-facing copy. A party membership is separate from a match seat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// A transient failure before admission.
    Interrupted,
    /// A running match lost its connection.
    Disconnected,
    /// The match server released the seat.
    SeatExpired,
    /// Client and server need compatible versions.
    VersionMismatch,
    /// The player stopped joining.
    Cancelled,
    /// The match host ended the session.
    HostLeft,
    /// Party admission hit capacity.
    PartyFull,
    /// Ask the service for a fresh ticket.
    TicketExpired,
    /// Request a new invitation.
    InviteExpired,
}

/// The single action to bind alongside a [Recovery].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryAction {
    /// Repeat the operation with fresh credentials.
    Retry,
    /// Resume the reserved match seat.
    Rejoin,
    /// Install a compatible version.
    Update,
    /// Return to the menu.
    Back,
}

impl Recovery {
    /// Check again on click since a seat can expire while the prompt is visible.
    pub fn action(self, seats: &dyn SeatPolicy) -> RecoveryAction {
        use RecoveryAction::*;
        match self {
            Self::Interrupted | Self::TicketExpired => Retry,
            Self::Disconnected if seats.can_resume() => Rejoin,
            Self::VersionMismatch => Update,
            Self::Disconnected
            | Self::SeatExpired
            | Self::Cancelled
            | Self::HostLeft
            | Self::PartyFull
            | Self::InviteExpired => Back,
        }
    }
}

impl Failure {
    /// Classify a join failure. Account and input errors retain their specific [Self::advice].
    pub fn recovery(self) -> Option<Recovery> {
        match self {
            Self::Closed(Close {
                code: NORMAL | SHUTDOWN | ROOM_FAILED,
                ..
            }) => Some(Recovery::HostLeft),
            _ => match self.advice().1 {
                Action::Retry => Some(Recovery::Interrupted),
                Action::Update => Some(Recovery::VersionMismatch),
                _ => None,
            },
        }
    }

    /// Pair a display message with the suggested next action.
    pub fn advice(self) -> (&'static str, Action) {
        use Action::*;
        match self {
            Self::Closed(Close { code: NORMAL, .. }) => ("The room has closed.", Back),
            Self::Closed(Close { code: FULL, .. }) => (SERVER_FULL, Retry),
            Self::Closed(Close {
                code: ROOM_FAILED, ..
            }) => (crate::server::rooms::ROOM_FAILED, Back),
            Self::Closed(Close { code: REFUSED, .. }) => ("The room declined your request.", Back),
            Self::Closed(Close {
                code: PROTOCOL_ERROR,
                ..
            }) => ("The server could not read the request.", Retry),
            Self::Closed(Close {
                code: SEND_QUEUE_OVERFLOW,
                ..
            }) => ("The connection could not send data fast enough.", Retry),
            Self::Closed(Close { code: REPLACED, .. }) => {
                ("Another session took your place.", SignIn)
            }
            Self::Closed(Close { code: SHUTDOWN, .. }) => ("The server shut down.", Back),
            Self::Closed(Close { code: IDLE, .. }) => {
                ("You were disconnected after being idle.", Retry)
            }
            Self::Closed(Close {
                code: RECEIVE_QUEUE_OVERFLOW,
                ..
            }) => ("Incoming data arrived too quickly.", Retry),
            Self::Closed(Close {
                code: INCOMPATIBLE, ..
            })
            | Self::Version(Compatibility::Incompatible) => {
                ("You need the same version as the server.", Update)
            }
            Self::Closed(_) => ("You lost the connection.", Retry),
            Self::Version(Compatibility::UpdateAvailable) => {
                ("Get the latest version to join.", Update)
            }
            Self::Version(Compatibility::Compatible) => {
                ("Your version matches the server.", Continue)
            }
            Self::Dial(_) => ("The connection could not be opened.", Retry),
            Self::Handshake(_) => ("The server could not complete the join.", Retry),
            Self::HandshakeFull => ("Too much data arrived before a seat was assigned.", Retry),
            Self::Account => ("Sign in again to continue.", SignIn),
            Self::Assets => ("Some files could not load.", Retry),
            Self::InvalidCode => ("Enter the 4 to 6 characters in your code.", Back),
            Self::Timeout => ("The server took too long to respond.", Retry),
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.advice().0)
    }
}
impl std::error::Error for Failure {}

/// Return `None` for a match and a version failure for either update result.
pub fn compatibility(result: Compatibility) -> Option<Failure> {
    (result != Compatibility::Compatible).then_some(Failure::Version(result))
}

#[derive(Clone, Debug, Eq, PartialEq)]
/// Work reported by a connection or loading task.
pub struct Progress {
    /// Display label.
    pub task: String,
    /// Completed work in task-defined units.
    pub done: u64,
    /// Expected work in the same units, or `None` when unknown.
    pub total: Option<u64>,
}

/// Opaque identifiers supplied by the game or its account binding.
pub type PlayerId = u64;

#[derive(Clone, Debug, PartialEq, Eq)]
/// One player in a roster.
pub struct Member {
    /// Unique within the roster.
    pub id: PlayerId,
    /// Display name, which must contain non-whitespace text.
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// Confirmed group that travels together.
pub struct Party {
    /// ID of a member of this party.
    pub leader: PlayerId,
    /// Nonempty roster with distinct IDs.
    pub members: Vec<Member>,
}

fn valid(members: &[Member]) -> bool {
    !members.is_empty()
        && members
            .iter()
            .enumerate()
            .all(|(i, m)| !m.name.trim().is_empty() && !members[..i].iter().any(|p| p.id == m.id))
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// Social entry for display.
pub struct Friend {
    /// Friend identity.
    pub player: Member,
    /// Status text from the binding.
    pub presence: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// Pending invitation.
pub struct Invitation {
    /// Handle to pass to [Social::respond].
    pub id: u64,
    /// Sender identity.
    pub from: Member,
}

/// Read snapshots and submit intents. The binding sends PartyChanged on confirmation.
pub trait Social {
    /// Borrow the latest friend list.
    fn friends(&self) -> &[Friend];
    /// Borrow outstanding invitations.
    fn invitations(&self) -> &[Invitation];
    /// Request an invitation for this player.
    fn invite(&mut self, player: PlayerId);
    /// Accept when `accept` is true or decline otherwise.
    fn respond(&mut self, invitation: u64, accept: bool);
}

#[derive(Clone, Debug, Eq, PartialEq)]
/// Lobby seat and its current selection.
pub struct Slot {
    /// Team label.
    pub team: String,
    /// Faction label.
    pub faction: String,
    /// Occupant, if assigned.
    pub player: Option<Member>,
    /// Whether the seat counts as computer-controlled.
    pub ai: bool,
    /// Human readiness for the start check.
    pub ready: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
/// Snapshot of a room before play.
pub struct Lobby {
    /// Player allowed to start.
    pub host: PlayerId,
    /// Seats in display order.
    pub slots: Vec<Slot>,
    /// Time left until launch. Even zero blocks a second start until cleared.
    pub countdown: Option<Duration>,
}

impl Lobby {
    /// True for the host before countdown if at least one player is present and every non-AI seat
    /// is occupied and ready.
    pub fn can_start(&self, player: PlayerId) -> bool {
        player == self.host
            && self.countdown.is_none()
            && self.slots.iter().any(|s| s.player.is_some())
            && self
                .slots
                .iter()
                .all(|s| s.ai || (s.player.is_some() && s.ready))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
/// Loading status of one match participant.
pub struct PlayerLoad {
    /// Participant identity.
    pub player: Member,
    /// Last task update, initially absent.
    pub progress: Option<Progress>,
    /// Whether the participant finished loading, initially false.
    pub ready: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
/// Current screen and its data.
pub enum State {
    #[default]
    /// No active login (default).
    SignedOut,
    /// Account login in progress.
    SignIn,
    /// Guest login in progress.
    Guest,
    /// Party home screen.
    Hub,
    /// Waiting for a room by code.
    Joining(Code),
    /// Searching for a match.
    Queue {
        /// Time spent searching, initially zero.
        elapsed: Duration,
    },
    /// Room before launch.
    Lobby(Lobby),
    /// Waiting for readiness.
    ReadyCheck {
        /// Time left, floored at zero.
        remaining: Duration,
        /// Local acceptance, initially false.
        accepted: bool,
    },
    /// Establishing a session.
    Connecting(Progress),
    /// Waiting for every participant to load.
    Loading(Vec<PlayerLoad>),
    /// Play is active.
    InMatch,
    /// An existing match can be resumed.
    Reconnect,
    /// Failure awaiting user action.
    Error(Failure),
}

/// Input to [Flow::send]. The caller performs any network operations.
pub enum Event {
    /// Begin account login.
    SignIn,
    /// Begin guest login.
    Guest,
    /// Confirm login with a valid party.
    Accepted(Party),
    /// Replace the current party and announce a new leader if needed.
    PartyChanged(Party),
    /// Enter a code from the hub.
    Join(Code),
    /// Start searching from the hub.
    Queue,
    /// Enter or refresh the lobby.
    Lobby(Lobby),
    /// Start a ready check with a nonzero timeout.
    Check(Duration),
    /// Advance queue time or reduce the countdown or ready timer.
    Elapsed(Duration),
    /// Confirm before timeout.
    Accept,
    /// Return to the hub before accepting.
    Decline,
    /// Start or refresh connection progress.
    Connect(Progress),
    /// Actual match participants, including players outside the party.
    BeginLoad(Vec<Member>),
    /// Update an unfinished participant.
    Progress(PlayerId, Progress),
    /// Mark a participant ready and enter play when all are ready.
    Loaded(PlayerId),
    /// Offer reconnection for the current party.
    MatchRunning,
    /// Resume the running match.
    Resume,
    /// Return the party to the hub.
    MatchEnded,
    /// Display a failure and remember the pre-error state.
    Fail(Failure),
    /// Cancel the invite and return to the hub or sign-in screen.
    Back,
    /// Restore the previous state when advice allows retry.
    Retry,
    /// Clear all state, including the party.
    SignOut,
}

#[derive(Default)]
/// Party state machine. Starts signed out without an invitation.
pub struct Flow {
    state: State,
    party: Option<Party>,
    notice: Option<String>,
    retry: Option<State>,
    invite: Option<Code>,
}

impl Flow {
    /// Save a code to join once authentication succeeds.
    pub fn with_invite(invite: Option<Code>) -> Self {
        Self {
            invite,
            ..Self::default()
        }
    }
    /// Borrow the current screen.
    pub fn state(&self) -> &State {
        &self.state
    }
    /// Borrow the confirmed roster, if signed in.
    pub fn party(&self) -> Option<&Party> {
        self.party.as_ref()
    }
    /// Remove and return the latest leadership or timeout notice.
    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    /// Forward join observations. Seat assignment stays with the session owner.
    pub fn observe(&mut self, id: PlayerId, progress: JoinProgress) -> bool {
        let event = match progress {
            JoinProgress::Connecting(task) => Event::Connect(Progress {
                task: task.to_string(),
                done: 0,
                total: None,
            }),
            JoinProgress::Seat(_) => return false,
            JoinProgress::Loading { task, done, total } => Event::Progress(
                id,
                Progress {
                    task: task.to_string(),
                    done,
                    total,
                },
            ),
            JoinProgress::InMatch => Event::Loaded(id),
            JoinProgress::Error(failure) => Event::Fail(failure),
        };
        self.send(event)
    }

    /// Apply authoritative updates in order. Discard stale session replies at the IO boundary.
    /// Returns false if the event is invalid for the current state.
    pub fn send(&mut self, event: Event) -> bool {
        use State::*;
        match event {
            Event::Elapsed(dt) => {
                match &mut self.state {
                    Queue { elapsed } => *elapsed = elapsed.saturating_add(dt),
                    Lobby(l) => {
                        if let Some(t) = &mut l.countdown {
                            *t = t.saturating_sub(dt);
                        }
                    }
                    ReadyCheck {
                        remaining,
                        accepted,
                    } => {
                        *remaining = remaining.saturating_sub(dt);
                        if remaining.is_zero() && !*accepted {
                            self.notice =
                                Some("Time ran out. Your party is back in the hub.".into());
                            self.state = Hub;
                        }
                    }
                    _ => return false,
                }
                return true;
            }
            Event::PartyChanged(p) if self.party.is_some() && valid(&p.members) => {
                let Some(leader) = p.members.iter().find(|m| m.id == p.leader) else {
                    return false;
                };
                if self
                    .party
                    .as_ref()
                    .is_some_and(|old| old.leader != p.leader)
                {
                    self.notice = Some(format!("{} is now party leader.", leader.name));
                }
                self.party = Some(p);
                return true;
            }
            Event::Progress(id, _) | Event::Loaded(id) => {
                let Loading(players) = &mut self.state else {
                    return false;
                };
                let Some(player) = players.iter_mut().find(|p| p.player.id == id && !p.ready)
                else {
                    return false;
                };
                if let Event::Progress(_, p) = event {
                    player.progress = Some(p);
                } else {
                    player.ready = true;
                    if players.iter().all(|p| p.ready) {
                        self.state = InMatch;
                    }
                }
                return true;
            }
            _ => {}
        }
        self.state = match (&self.state, event) {
            (_, Event::SignOut) => {
                *self = Self::default();
                SignedOut
            }
            (_, Event::Fail(Failure::Version(Compatibility::Compatible))) => return false,
            (_, Event::Fail(f)) => {
                if !matches!(self.state, Error(_)) {
                    self.retry = Some(std::mem::take(&mut self.state));
                }
                Error(f)
            }
            (Error(f), Event::Retry) if f.advice().1 == Action::Retry => {
                self.retry.take().unwrap_or_default()
            }
            (SignedOut | Error(_), Event::SignIn) => {
                self.party = None;
                self.notice = None;
                self.retry = None;
                SignIn
            }
            (SignedOut, Event::Guest) => Guest,
            (Guest | SignIn, Event::Accepted(p))
                if valid(&p.members) && p.members.iter().any(|m| m.id == p.leader) =>
            {
                self.party = Some(p);
                self.retry = None;
                self.invite.take().map_or(Hub, Joining)
            }
            (Hub, Event::Join(c)) => Joining(c),
            (Hub, Event::Queue) => Queue {
                elapsed: Duration::ZERO,
            },
            (Hub | Joining(_) | Lobby(_), Event::Lobby(l)) => Lobby(l),
            (Queue { .. } | Lobby(_), Event::Check(t)) if !t.is_zero() => ReadyCheck {
                remaining: t,
                accepted: false,
            },
            (
                ReadyCheck {
                    remaining,
                    accepted: false,
                },
                Event::Accept,
            ) if !remaining.is_zero() => ReadyCheck {
                remaining: *remaining,
                accepted: true,
            },
            (
                ReadyCheck {
                    accepted: false, ..
                },
                Event::Decline,
            ) => Hub,
            (ReadyCheck { accepted: true, .. } | Connecting(_) | Reconnect, Event::Connect(p)) => {
                Connecting(p)
            }
            (Connecting(_) | ReadyCheck { accepted: true, .. }, Event::BeginLoad(players))
                if valid(&players) =>
            {
                Loading(
                    players
                        .into_iter()
                        .map(|player| PlayerLoad {
                            player,
                            progress: None,
                            ready: false,
                        })
                        .collect(),
                )
            }
            (Loading(_), Event::MatchRunning) => return false,
            (_, Event::MatchRunning) if self.party.is_some() => Reconnect,
            (Reconnect, Event::Resume) => InMatch,
            (
                InMatch | Reconnect | Loading(_) | Connecting(_) | ReadyCheck { .. } | Error(_),
                Event::MatchEnded,
            ) if self.party.is_some() => {
                self.retry = None;
                Hub
            }
            (_, Event::Back) => {
                self.invite = None;
                self.retry = None;
                if self.party.is_some() { Hub } else { SignedOut }
            }
            _ => return false,
        };
        true
    }
}

/// Keep this handle alive while the desktop owns the selection.
#[cfg(all(not(target_arch = "wasm32"), feature = "room-clipboard"))]
pub struct RoomClipboard(arboard::Clipboard);

#[cfg(all(not(target_arch = "wasm32"), feature = "room-clipboard"))]
impl RoomClipboard {
    /// Acquire the system clipboard.
    pub fn open() -> Result<Self, arboard::Error> {
        arboard::Clipboard::new().map(Self)
    }
    /// Write the uppercase room code.
    pub fn copy(&mut self, code: Code) -> Result<(), arboard::Error> {
        self.0.set_text(code.text().to_owned())
    }
    /// Read clipboard text. Invalid codes return `Ok(None)`.
    pub fn paste(&mut self) -> Result<Option<Code>, arboard::Error> {
        Ok(Code::parse(&self.0.get_text()?))
    }
}

#[cfg(all(target_arch = "wasm32", feature = "client-web"))]
/// Browser clipboard access for room codes.
pub mod browser {
    use super::Code;
    use wasm_bindgen::JsValue;
    use wasm_bindgen_futures::JsFuture;
    fn clipboard() -> Result<web_sys::Clipboard, JsValue> {
        let nav = web_sys::window().ok_or(JsValue::UNDEFINED)?.navigator();
        if !js_sys::Reflect::has(&nav, &JsValue::from_str("clipboard"))? {
            return Err(JsValue::UNDEFINED);
        }
        Ok(nav.clipboard())
    }
    /// Write the code or return the browser error.
    pub async fn copy(code: Code) -> Result<(), JsValue> {
        JsFuture::from(clipboard()?.write_text(code.text()))
            .await
            .map(|_| ())
    }
    /// Read a code, returning `None` for invalid text and propagating clipboard errors.
    pub async fn paste() -> Result<Option<Code>, JsValue> {
        Ok(JsFuture::from(clipboard()?.read_text())
            .await?
            .as_string()
            .as_deref()
            .and_then(Code::parse))
    }
}
