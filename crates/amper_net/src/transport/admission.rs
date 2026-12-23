use super::{Close, Player, close_code};
use amper_accounts::ticket::{Audience, LoginId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Guests {
    Allow,
    Refuse,
}

use crate::status::Compat;
use bytes::Bytes;
use std::{collections::VecDeque, time::Duration};

pub(super) const SECOND: Duration = Duration::from_secs(1);
pub(super) const JOIN_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const PROTOCOL_ERROR: Close = Close::from_code(2);
/// The server has no room for the connection: every join permit is held, or a full pending pool
/// gave the slot to another source. Code 3 is only for a reliable queue that overflowed.
#[cfg(all(feature = "server", not(target_arch = "wasm32")))]
pub(super) const REFUSED: Close = Close::from_code(1);

/// How many inbound control frames one connection may deliver in a sliding
/// window. A frame past the budget is not dropped: the server stops reading
/// that connection's control frames until the window has room, so the frame
/// and everything queued behind it arrive late and in order. The sender sees
/// that as ordinary flow control and, if it keeps sending, as
/// [SendError::Full](super::SendError::Full).
///
/// WebTransport holds back only the control stream. A WebSocket carries
/// datagrams on the same ordered stream, so its inputs wait too.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ControlBudget {
    pub frames: u16,
    pub window: Duration,
}

impl ControlBudget {
    pub const fn new(frames: u16, window: Duration) -> Self {
        Self { frames, window }
    }

    pub const fn per_second(frames: u16) -> Self {
        Self::new(frames, SECOND)
    }
}

/// Stable control-message tags, the inbound control budgets and the
/// application's encoded chat refusal. Build with [ControlPolicy::new]: the
/// struct can gain fields.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ControlPolicy {
    pub join_kind: u8,
    /// Additional kinds allowed as the first control frame. Admission checks
    /// the kind byte and leaves version validation to the application.
    pub additional_first_kinds: &'static [u8],
    pub chat_kind: u8,
    /// Encodes the application's ChatRefused wire body from the rejected chat.
    /// Chat past its own limit (5 in 10 s) is answered with this and not
    /// delivered. Without an encoder that chat is dropped.
    pub chat_refused: Option<fn(&[u8]) -> Bytes>,
    /// Shared by every kind that has no entry in `kind_budgets`.
    pub budget: ControlBudget,
    /// Kinds with a budget of their own, as `(kind byte, budget)`. Such a kind
    /// does not draw on the shared budget, so a burst of it (a chunked
    /// download, say) leaves the shared budget to everything else.
    pub kind_budgets: &'static [(u8, ControlBudget)],
    pub(super) compat: Option<Compat>,
    pub(super) accounts: Option<(Audience, Guests)>,
    pub(super) retain_ticket: bool,
}

impl ControlPolicy {
    /// Retain the verified play credential for a trusted account service relay.
    pub fn with_ticket_relay(mut self) -> Self {
        self.retain_ticket = true;
        self
    }
    /// Bind the verifier with Verifier::for_game before configuring admission.
    pub fn with_accounts(mut self, verifier: Audience, guests: Guests) -> Self {
        self.accounts = Some((verifier, guests));
        self
    }
    /// A policy that admits only `join_kind` as the first control frame,
    /// drops rate-limited chat without a reply and shares 20 frames per
    /// second among every kind.
    pub const fn new(join_kind: u8, chat_kind: u8) -> Self {
        Self {
            join_kind,
            additional_first_kinds: &[],
            chat_kind,
            chat_refused: None,
            budget: ControlBudget::per_second(20),
            kind_budgets: &[],
            compat: None,
            accounts: None,
            retain_ticket: false,
        }
    }

    /// A policy for a game with no chat: no kind pays the 5-in-10-s chat
    /// limit, and every kind shares the 20-per-second budget.
    ///
    /// [ControlPolicy::new] needs a chat kind even where no client can send
    /// one. This names kind 255, which no engine control frame uses; send it
    /// yourself only if you mean it to be treated as chat.
    pub const fn without_chat(join_kind: u8) -> Self {
        Self::new(join_kind, u8::MAX)
    }

    /// Requires a compatible preface before the first application control frame.
    pub const fn with_compat(mut self, compat: Compat) -> Self {
        self.compat = Some(compat);
        self
    }

    /// Replaces the budget shared by every kind without its own.
    pub const fn with_budget(mut self, budget: ControlBudget) -> Self {
        self.budget = budget;
        self
    }

    /// Gives the listed kinds budgets of their own, as `(kind byte, budget)`.
    pub const fn with_kind_budgets(mut self, budgets: &'static [(u8, ControlBudget)]) -> Self {
        self.kind_budgets = budgets;
        self
    }

    pub const fn with_additional_first_kinds(mut self, kinds: &'static [u8]) -> Self {
        self.additional_first_kinds = kinds;
        self
    }

    pub const fn with_chat_refused(mut self, encode: fn(&[u8]) -> Bytes) -> Self {
        self.chat_refused = Some(encode);
        self
    }
}

pub(super) enum Control {
    Deliver,
    /// A frame the link itself used up, such as the compat join preface:
    /// neither delivered nor counted as a drop.
    Consumed,
    Drop,
    Reply(Bytes),
    /// The frame's budget is spent. Offer the same frame again once this much
    /// time has passed since the connection opened; nothing was counted.
    Wait(Duration),
}

pub(super) struct ControlIngress {
    policy: Option<ControlPolicy>,
    joined: bool,
    compat_verified: bool,
    pub(super) ticket: Option<String>,
    pub(super) player: Option<Player>,
    pub(super) login: Option<LoginId>,
    control: Window,
    kinds: Box<[(u8, Window)]>,
    chat: Window,
}

impl ControlIngress {
    pub fn new(policy: Option<ControlPolicy>, attached: bool) -> Self {
        let window = |budget: ControlBudget| Window::new(budget.frames.into(), budget.window);
        Self {
            joined: attached || policy.is_none(),
            compat_verified: false,
            ticket: None,
            player: None,
            login: None,
            control: window(
                policy
                    .as_ref()
                    .map_or(ControlBudget::per_second(20), |policy| policy.budget),
            ),
            kinds: policy.as_ref().map_or_else(Box::default, |policy| {
                policy
                    .kind_budgets
                    .iter()
                    .map(|&(kind, budget)| (kind, window(budget)))
                    .collect()
            }),
            policy,
            chat: Window::new(5, Duration::from_secs(10)),
        }
    }

    pub fn joined(&self) -> bool {
        self.joined
    }

    pub fn expired(&self, elapsed: Duration) -> bool {
        !self.joined && elapsed >= JOIN_TIMEOUT
    }

    pub fn receive(
        &mut self,
        elapsed: Duration,
        payload: &[u8],
        admit: impl FnOnce() -> Result<(), Close>,
    ) -> Result<Control, Close> {
        let Some(policy) = &self.policy else {
            return Ok(Control::Deliver);
        };
        let kind = payload.get(1).copied();
        if !self.joined {
            if self.expired(elapsed) {
                return Err(PROTOCOL_ERROR);
            }
            if let Some(compat) = policy.compat
                && !self.compat_verified
            {
                if payload != compat.join_preface() {
                    return Err(Close::from_code(close_code::INCOMPATIBLE));
                }
                self.compat_verified = true;
                return Ok(Control::Consumed);
            }
            if let Some((verifier, guests)) = &policy.accounts {
                let denied = Close::from_code(close_code::UNAUTHORIZED);
                if let Some(bytes) = payload.strip_prefix(super::TICKET_PREFIX) {
                    if self.ticket.is_some() || bytes.len() > 4096 {
                        return Err(denied);
                    }
                    self.ticket = Some(std::str::from_utf8(bytes).map_err(|_| denied)?.to_owned());
                    return Ok(Control::Consumed);
                }
                if let Some(ticket) = self.ticket.take() {
                    #[allow(clippy::disallowed_methods)] // Tickets carry UTC epoch seconds.
                    let now = web_time::SystemTime::now()
                        .duration_since(web_time::UNIX_EPOCH)
                        .map_err(|_| denied)?
                        .as_secs() as i64;
                    let (player, login) =
                        verifier.verify_login(&ticket, now).map_err(|_| denied)?;
                    (self.player, self.login) = (Some(player), login);
                    if policy.retain_ticket {
                        self.ticket = Some(ticket);
                    }
                }
                if *guests == Guests::Refuse && self.player.as_ref().is_none_or(|p| p.guest) {
                    return Err(denied);
                }
            }
            if kind.is_none_or(|kind| {
                kind != policy.join_kind && !policy.additional_first_kinds.contains(&kind)
            }) {
                return Err(PROTOCOL_ERROR);
            }
            admit()?;
            self.joined = true;
        }
        let budget = self
            .kinds
            .iter_mut()
            .find(|(own, _)| Some(*own) == kind)
            .map_or(&mut self.control, |(_, window)| window);
        if let Some(ready) = budget.ready_at(elapsed) {
            return Ok(Control::Wait(ready));
        }
        budget.admit(elapsed, 1);
        if kind == Some(policy.chat_kind) && !self.chat.admit(elapsed, 1) {
            return Ok(policy
                .chat_refused
                .map_or(Control::Drop, |encode| Control::Reply(encode(payload))));
        }
        Ok(Control::Deliver)
    }
}

pub(super) struct Window {
    events: VecDeque<Duration>,
    duration: Duration,
    limit: usize,
}

impl Window {
    pub fn new(limit: usize, duration: Duration) -> Self {
        // A zero budget could never admit a frame, which would stall the link.
        let limit = limit.max(1);
        Self {
            events: VecDeque::with_capacity(limit),
            duration,
            limit,
        }
    }

    fn expire(&mut self, now: Duration) {
        while self
            .events
            .front()
            .is_some_and(|&time| now.saturating_sub(time) >= self.duration)
        {
            self.events.pop_front();
        }
    }

    /// `None` when one more event fits at `now`, else when the oldest leaves.
    pub fn ready_at(&mut self, now: Duration) -> Option<Duration> {
        self.expire(now);
        (self.events.len() >= self.limit).then(|| self.events[0] + self.duration)
    }

    pub fn admit(&mut self, now: Duration, count: u64) -> bool {
        self.expire(now);
        let room = (self.limit - self.events.len()) as u64;
        self.events
            .extend(std::iter::repeat_n(now, count.min(room) as usize));
        count <= room
    }
}
