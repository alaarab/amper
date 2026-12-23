use super::{queue::Shared, *};
#[cfg(feature = "server")]
use crate::transport::admission::REFUSED;
use crate::transport::admission::{
    Control, ControlIngress, JOIN_TIMEOUT, PROTOCOL_ERROR, SECOND, Window,
};
use std::cell::RefCell;
#[cfg(feature = "server")]
use std::{
    collections::{BTreeMap, btree_map::Entry},
    net::{IpAddr, Ipv6Addr},
    sync::{Arc, Mutex},
};
#[cfg(feature = "server")]
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[cfg(feature = "server")]
pub(super) const PENDING_LIMIT: usize = 32;
/// Pending handshakes one source may hold. A source is an IPv4 address or an
/// IPv6 /64, the smallest block a provider hands to one subscriber.
#[cfg(feature = "server")]
pub(super) const PENDING_PER_SOURCE: usize = 4;

/// Connections admitted but not yet joined, on one listener. A full pool
/// still admits a source that holds fewer slots than the largest holder: it
/// takes that holder's oldest slot and the server closes the connection
/// there with code 1 (refused). Sources that keep the pool full therefore cannot shut
/// out a new one; to evict a source holding one slot, an attacker needs more
/// than `PENDING_LIMIT` sources of its own.
#[cfg(feature = "server")]
#[derive(Default)]
pub(super) struct PendingPool(Arc<Mutex<Pending>>);

#[cfg(feature = "server")]
#[derive(Default)]
struct Pending {
    /// Keyed by admission order, so the first slot of a source is its oldest.
    slots: BTreeMap<u64, Slot>,
    by_source: BTreeMap<IpAddr, usize>,
    next: u64,
}

#[cfg(feature = "server")]
struct Slot {
    source: IpAddr,
    shared: Arc<Shared>,
}

#[cfg(feature = "server")]
impl Pending {
    fn remove(&mut self, id: u64) -> Option<Slot> {
        let slot = self.slots.remove(&id)?;
        if let Entry::Occupied(mut held) = self.by_source.entry(slot.source) {
            *held.get_mut() -= 1;
            if *held.get() == 0 {
                held.remove();
            }
        }
        Some(slot)
    }

    /// Frees the oldest slot of the largest holder if it holds more than
    /// `held`, and returns it.
    fn reclaim(&mut self, held: usize) -> Option<Slot> {
        let most = self.by_source.values().copied().max()?;
        if most <= held {
            return None;
        }
        let (&oldest, _) = self
            .slots
            .iter()
            .find(|(_, slot)| self.by_source[&slot.source] == most)?;
        self.remove(oldest)
    }
}

#[cfg(feature = "server")]
fn source(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(ip) => IpAddr::V6(Ipv6Addr::from(u128::from(ip) & !(u128::MAX >> 64))),
        ip => ip,
    }
}

#[cfg(feature = "server")]
impl PendingPool {
    /// `shared` belongs to the new connection; a later admission may close it
    /// through it until it joins.
    pub fn admit(
        &self,
        peer: SocketAddr,
        joined: &Arc<Semaphore>,
        shared: &Arc<Shared>,
    ) -> Option<JoinAdmission> {
        let source = source(peer.ip());
        let mut pending = self.0.lock().unwrap();
        let held = pending.by_source.get(&source).copied().unwrap_or(0);
        if held == PENDING_PER_SOURCE {
            return None;
        }
        let reclaimed = if pending.slots.len() == PENDING_LIMIT {
            Some(pending.reclaim(held)?)
        } else {
            None
        };
        let id = pending.next;
        pending.next += 1;
        pending.slots.insert(
            id,
            Slot {
                source,
                shared: shared.clone(),
            },
        );
        *pending.by_source.entry(source).or_default() += 1;
        drop(pending);
        if let Some(slot) = reclaimed {
            slot.shared
                .request_close(REFUSED, "pending handshake reclaimed");
        }
        Some(JoinAdmission::Pending {
            _slot: PendingSlot {
                pending: self.0.clone(),
                id,
            },
            joined: joined.clone(),
        })
    }
}

#[cfg(feature = "server")]
pub(super) struct PendingSlot {
    pending: Arc<Mutex<Pending>>,
    id: u64,
}

#[cfg(feature = "server")]
impl Drop for PendingSlot {
    fn drop(&mut self) {
        // A reclaimed slot is already gone. Drop the connection's state
        // after releasing the lock.
        let _slot = self.pending.lock().unwrap().remove(self.id);
    }
}

#[cfg(feature = "server")]
pub(super) enum JoinAdmission {
    Pending {
        _slot: PendingSlot,
        joined: Arc<Semaphore>,
    },
    Joined {
        _permit: OwnedSemaphorePermit,
    },
}

#[cfg(feature = "server")]
impl JoinAdmission {
    fn join(&mut self) -> Result<(), Close> {
        if let Self::Pending { joined, .. } = self {
            let permit = joined.clone().try_acquire_owned().map_err(|_| REFUSED)?;
            *self = Self::Joined { _permit: permit };
        }
        Ok(())
    }
}

struct State {
    #[cfg(feature = "server")]
    admission: Option<JoinAdmission>,
    datagrams: Window,
    malformed: Window,
    control: ControlIngress,
}

pub(super) struct Ingress<'a> {
    open_time: Instant,
    state: RefCell<State>,
    shared: &'a Shared,
}

impl<'a> Ingress<'a> {
    pub fn new(
        shared: &'a Shared,
        policy: Option<ControlPolicy>,
        open_time: Instant,
        #[cfg(feature = "server")] admission: Option<JoinAdmission>,
    ) -> Self {
        Self {
            open_time,
            shared,
            state: RefCell::new(State {
                #[cfg(feature = "server")]
                admission,
                datagrams: Window::new(200, SECOND),
                malformed: Window::new(50, SECOND),
                control: ControlIngress::new(policy, false),
            }),
        }
    }

    pub fn datagram(&self, payload: &[u8]) -> Result<bool, WireError> {
        if payload.len() > MAX_DATAGRAM {
            self.shared.drop_inbound();
            self.malformed(1)?;
            return Ok(false);
        }
        let mut state = self.state.borrow_mut();
        let admitted = state.datagrams.admit(self.open_time.elapsed(), 1) && state.control.joined();
        if !admitted {
            self.shared.drop_inbound();
        }
        Ok(admitted)
    }

    /// Admits one control frame, first waiting for room in its budget. While
    /// this waits the caller reads nothing more from the connection, so the
    /// peer's flow control holds the rest back and no frame is dropped.
    pub async fn control(&self, payload: &[u8]) -> Result<Control, WireError> {
        let mut delayed = false;
        loop {
            match self.try_control(payload)? {
                Control::Wait(ready) => {
                    if !std::mem::replace(&mut delayed, true) {
                        self.shared.count_control_delay();
                    }
                    tokio::time::sleep_until(self.open_time + ready).await;
                }
                outcome => return Ok(outcome),
            }
        }
    }

    fn try_control(&self, payload: &[u8]) -> Result<Control, WireError> {
        let mut state = self.state.borrow_mut();
        let State {
            control,
            #[cfg(feature = "server")]
            admission,
            ..
        } = &mut *state;
        let outcome = control.receive(self.open_time.elapsed(), payload, || {
            #[cfg(feature = "server")]
            if let Some(admission) = admission {
                admission.join()?;
            }
            Ok(())
        });
        if outcome.is_ok()
            && control.joined()
            && let Some(player) = control.player.take()
        {
            if let Some(ticket) = control.ticket.take() {
                let _ = self.shared.relay.set(ticket);
            }
            if let Some(login) = control.login {
                let _ = self.shared.login.set(login);
            }
            let _ = self.shared.player.set(player);
        }
        match outcome {
            Ok(outcome @ (Control::Deliver | Control::Consumed | Control::Wait(_))) => Ok(outcome),
            Ok(outcome) => {
                self.shared.count_control_drop();
                Ok(outcome)
            }
            Err(PROTOCOL_ERROR) => Err(WireError::Protocol),
            Err(close) => Err(WireError::Disconnected(close)),
        }
    }

    fn malformed(&self, count: u64) -> Result<(), WireError> {
        self.shared.count_malformed(count);
        if self
            .state
            .borrow_mut()
            .malformed
            .admit(self.open_time.elapsed(), count)
        {
            Ok(())
        } else {
            Err(WireError::Protocol)
        }
    }

    pub async fn watch(&self) -> WireError {
        tokio::time::sleep_until(self.open_time + JOIN_TIMEOUT).await;
        if self.state.borrow().control.joined() {
            std::future::pending().await
        } else {
            WireError::Protocol
        }
    }

    pub async fn count_reports(&self) -> WireError {
        loop {
            let count = self.shared.malformed_reports().await;
            self.shared.drop_reported(count);
            if let Err(error) = self.malformed(count) {
                return error;
            }
        }
    }
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;
    use crate::transport::native::queue::{GameLink, pair};
    use crate::transport::test_policy;

    #[test]
    fn first_control_requires_an_admitted_kind_before_the_deadline() {
        let (_game, io) = pair(TransportKind::WebSocket, true);
        let default = test_policy(&[]);
        let extra = ControlPolicy {
            additional_first_kinds: &[9, 32],
            ..default.clone()
        };
        // wall-clock: epoch, when the connection's join deadline starts
        let now = Instant::now();
        for (policy, opened, frame, deliver) in [
            (&default, now, &[1, 1][..], true),
            (&default, now, &[1, 9], false),
            (&default, now, &[1, 32], false),
            (&extra, now, &[1], false),
            (&extra, now, &[1, 33], false),
            (&extra, now, &[255, 1], true),
            (&extra, now, &[255, 9], true),
            (&extra, now, &[255, 32], true),
            (&extra, now - JOIN_TIMEOUT, &[255, 9], false),
        ] {
            let ingress = Ingress::new(&io.shared, Some(policy.clone()), opened, None);
            let result = ingress.try_control(frame);
            if deliver {
                assert!(matches!(result, Ok(Control::Deliver)), "{frame:?}");
            } else {
                assert!(matches!(result, Err(WireError::Protocol)), "{frame:?}");
            }
        }
    }

    #[test]
    fn additional_first_kind_counts_toward_the_control_rate_limit() {
        let (_game, io) = pair(TransportKind::WebSocket, true);
        let policy = ControlPolicy {
            additional_first_kinds: &[9],
            ..test_policy(&[])
        };
        // wall-clock: epoch, when the connection's join deadline starts
        let ingress = Ingress::new(&io.shared, Some(policy), Instant::now(), None);
        assert!(matches!(ingress.try_control(&[1, 9]), Ok(Control::Deliver)));
        for _ in 0..19 {
            // After admission, control kinds are left to the application.
            assert!(matches!(
                ingress.try_control(&[1, 32]),
                Ok(Control::Deliver)
            ));
        }
        // The 21st frame is held back, not dropped: it is due when the first leaves the window.
        assert!(matches!(
            ingress.try_control(&[1, 32]),
            Ok(Control::Wait(ready)) if ready >= SECOND
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn control_past_its_budget_waits_for_room_and_is_delivered() {
        let (game, io) = pair(TransportKind::WebSocket, true);
        // wall-clock: paused clock
        let opened = Instant::now();
        let ingress = Ingress::new(&io.shared, Some(test_policy(&[])), opened, None);
        for _ in 0..20 {
            assert!(matches!(
                ingress.control(&[1, 1]).await,
                Ok(Control::Deliver)
            ));
        }
        assert_eq!(opened.elapsed(), Duration::ZERO);
        // The 21st returns once the first has left the one-second window.
        assert!(matches!(
            ingress.control(&[1, 12]).await,
            Ok(Control::Deliver)
        ));
        assert_eq!(opened.elapsed(), SECOND);
        let stats = game.stats();
        assert_eq!(stats.control_frames_delayed_inbound, 1);
        assert_eq!(stats.control_frames_dropped_inbound, 0);
    }

    #[test]
    fn pending_sessions_use_joined_capacity_only_on_admission() {
        let pending = PendingPool::default();
        let joined = Arc::new(Semaphore::new(1));
        let peer: SocketAddr = "127.0.0.1:1234".parse().unwrap();
        // wall-clock: epoch, when the connection's join deadline starts
        let started = Instant::now();
        let (_game, io) = pair(TransportKind::WebSocket, true);
        let policy = ControlPolicy {
            additional_first_kinds: &[9, 32],
            ..test_policy(&[])
        };
        let connection = || {
            Ingress::new(
                &io.shared,
                Some(policy.clone()),
                started,
                Some(pending.admit(peer, &joined, &io.shared).unwrap()),
            )
        };
        let idle = connection();
        let ready = connection();
        assert!(matches!(ready.try_control(&[1, 9]), Ok(Control::Deliver)));
        assert!(matches!(
            idle.try_control(&[1, 32]),
            Err(WireError::Disconnected(close)) if close == REFUSED
        ));
        drop(ready);
        assert!(matches!(idle.try_control(&[1, 1]), Ok(Control::Deliver)));
    }

    struct Admitted {
        // Dropping the game side would request its own close.
        _link: GameLink,
        _admission: JoinAdmission,
        shared: Arc<Shared>,
    }

    impl Admitted {
        fn reclaimed(&self) -> bool {
            self.shared.requested().map(|request| request.close) == Some(REFUSED)
        }
    }

    fn admit(pending: &PendingPool, peer: &str) -> Option<Admitted> {
        let (link, io) = pair(TransportKind::WebSocket, true);
        let joined = Arc::new(Semaphore::new(PENDING_LIMIT));
        let admission = pending.admit(peer.parse().unwrap(), &joined, &io.shared)?;
        Some(Admitted {
            _link: link,
            _admission: admission,
            shared: io.shared.clone(),
        })
    }

    #[test]
    fn pending_pool_caps_each_source_and_recycles_slots() {
        let pending = PendingPool::default();
        // One IPv6 /64 is one source.
        let mut slots: Vec<_> = (1..=PENDING_PER_SOURCE)
            .map(|host| admit(&pending, &format!("[2001:db8::{host}]:443")).unwrap())
            .collect();
        assert!(admit(&pending, "[2001:db8::ffff:1]:443").is_none());
        assert!(admit(&pending, "[2001:db8:0:1::1]:443").is_some());
        drop(slots.pop());
        slots.push(admit(&pending, "[2001:db8::ffff:1]:443").unwrap());
        // An IPv4-mapped IPv6 address is its IPv4 address.
        for _ in 0..PENDING_PER_SOURCE {
            slots.push(admit(&pending, "[::ffff:192.0.2.1]:443").unwrap());
        }
        assert!(admit(&pending, "192.0.2.1:443").is_none());
    }

    #[test]
    fn full_pending_pool_reclaims_the_largest_sources_oldest_slot() {
        let pending = PendingPool::default();
        let large: Vec<_> = (0..PENDING_PER_SOURCE)
            .map(|_| admit(&pending, "192.0.2.1:443").unwrap())
            .collect();
        let rest: Vec<_> = (0..PENDING_LIMIT - PENDING_PER_SOURCE)
            .map(|host| admit(&pending, &format!("198.51.100.{host}:443")).unwrap())
            .collect();

        // A newcomer takes slots from the largest holder, oldest first, until
        // it holds as many: here two each.
        let newcomer: Vec<_> = (0..2)
            .map(|_| admit(&pending, "203.0.113.1:443").unwrap())
            .collect();
        assert!(admit(&pending, "203.0.113.1:443").is_none());
        let reclaimed: Vec<_> = large.iter().map(Admitted::reclaimed).collect();
        assert_eq!(reclaimed, [true, true, false, false]);
        assert!(!rest.iter().chain(&newcomer).any(Admitted::reclaimed));

        // Dropping a reclaimed slot frees nothing twice, and among equal
        // holders the older slot goes first.
        let mut large = large.into_iter();
        drop(large.next());
        let large: Vec<_> = large.collect();
        let other = admit(&pending, "203.0.113.2:443").unwrap();
        let reclaimed: Vec<_> = large.iter().map(Admitted::reclaimed).collect();
        assert_eq!(reclaimed, [true, true, false]);
        assert!(!newcomer.iter().chain([&other]).any(Admitted::reclaimed));

        // With one slot per source, only a source holding none gets in.
        let pending = PendingPool::default();
        let single: Vec<_> = (0..PENDING_LIMIT)
            .map(|host| admit(&pending, &format!("198.51.100.{host}:443")).unwrap())
            .collect();
        assert!(admit(&pending, "198.51.100.5:443").is_none());
        assert!(admit(&pending, "203.0.113.1:443").is_some());
        let reclaimed: Vec<_> = single.iter().map(Admitted::reclaimed).collect();
        assert!(reclaimed[0] && !reclaimed[1..].contains(&true));
    }
}
