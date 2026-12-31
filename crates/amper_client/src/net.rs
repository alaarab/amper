//! The frame driver for a replication session, including local browser practice.

use crate::{
    app::{AfterAnimCx, PresentCx, SimCx},
    glam::Vec2,
    input::{ActionState, TickEdges},
};
use amper_core::{Predicted, Rng, Seat, Tick};
use amper_net::{
    server::{ServerLoop, ServerMatch},
    transport::{ConnId, MemAction, MemServer, Transport},
};
use std::time::Duration;

pub use amper_core::predictor::Reconciled;
pub use amper_net::{
    client::{
        ClientSession, Due, EventSource as DueSource, GameSample, Join, JoinError, JoinProtocol,
        JoinState, Remote,
        input::Sample,
        interpolation::{Bounds, Interpolated},
    },
    replicate::{PredictReplication, Replicate, SessionConfig},
    transport,
};
pub use amper_net::{flow, lobby};

/// Server-side simulation and replication used for local practice.
pub struct LocalAuthority<R: Predicted, P: Replicate<R>> {
    /// Initial authoritative world, separate from client prediction.
    pub world: R,
    /// Produces the authority’s replicated updates.
    pub replicator: P,
}

#[derive(Clone, Copy, Debug, Default)]
/// Delay and datagram loss applied to the in-memory practice connection.
pub struct NetsimProfile {
    /// One-way latency on the practice connection.
    pub latency_ms: u32,
    /// Datagram drop probability from zero to one, leaving reliable channels intact.
    pub loss: f32,
}

/// Transport selection for a remote match.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RemoteTransport {
    #[default]
    /// Use the transport connector’s normal selection and fallback policy.
    Auto,
    /// Connect using WebTransport directly.
    WebTransport,
    /// Connect using WebSocket directly.
    WebSocket,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Connection phase last observed by the match driver.
pub enum LinkState {
    /// Waiting for the transport to open.
    Connecting,
    /// Transport open, waiting for the session clock to start.
    Joining,
    /// The session clock has started. Prediction and input may still be suspended.
    Live,
    /// Waiting for the session to resume on a replacement transport.
    Reconnecting,
    /// The match finished or the transport closed.
    Ended(
        /// Normal termination or a diagnostic for an abnormal close.
        Result<(), &'static str>,
    ),
}

#[derive(Clone, Copy, Debug, Default)]
/// Timing and prediction diagnostics updated during simulation.
pub struct LinkStats {
    /// Estimated round trip in milliseconds, zero before the first estimate.
    pub rtt_ms: f32,
    /// Transport kind sampled during simulation, absent before the first sample.
    pub transport: Option<transport::TransportKind>,
    /// Classified same-tick corrections over five centimeters, ordered by substituted, external,
    /// contact and unexplained causes. Corrections left unclassified by the policy are excluded.
    pub corrections_by_cause: [u64; 4],
    /// Number of abrupt predictor corrections.
    pub snaps: u64,
    /// Number of session clock resynchronizations.
    pub clock_resyncs: u64,
    /// Prediction ticks produced in the latest frame.
    pub predicted_ticks: u32,
    /// Cumulative ticks stepped by the in-process authority.
    pub authority_ticks: u64,
}

struct Practice<R: Predicted, P: Replicate<R>, const NU: usize, const NX: usize> {
    authority: ServerLoop<R, P, NU, NX>,
    server: MemServer,
    conn: ConnId,
    seat: Seat,
    seats: usize,
    pending: Option<LocalAuthority<R, P>>,
}

/// One game's link to a match: a client session over a transport, or an in-process authority
/// for local practice. Call [`MatchLink::simulate`] from `Game::simulate`, then
/// [`MatchLink::present`] and [`MatchLink::after_anim`] with a [`Presenter`].
pub struct MatchLink<
    R: Predicted,
    P: PredictReplication<R, NU, NX>,
    const NU: usize = 128,
    const NX: usize = 128,
> {
    session: ClientSession<R, P, NU, NX>,
    transport: Box<dyn Transport>,
    practice: Option<Box<Practice<R, P, NU, NX>>>,
    state: LinkState,
    now: Duration,
    stats: LinkStats,
}

impl<R: Predicted, P: PredictReplication<R, NU, NX>, const NU: usize, const NX: usize>
    MatchLink<R, P, NU, NX>
{
    /// Use an established transport after the game's control handshake has supplied its session.
    pub fn connect(transport: Box<dyn Transport>, session: ClientSession<R, P, NU, NX>) -> Self {
        let state = if transport.is_open() {
            LinkState::Joining
        } else {
            LinkState::Connecting
        };
        Self {
            session,
            transport,
            practice: None,
            state,
            now: Duration::ZERO,
            stats: LinkStats::default(),
        }
    }

    /// Replace a remote transport after the game has admitted the same match and seat.
    pub fn reconnect(&mut self, transport: Box<dyn Transport>) -> bool {
        if self.practice.is_some() {
            return false;
        }
        self.session.rejoin();
        self.transport = transport;
        self.state = LinkState::Reconnecting;
        true
    }

    /// Dial a remote match when the session is known. For a game-specific admission
    /// handshake, dial through [transport] and pass the admitted connection to [Self::connect].
    /// The same [transport::ConnectConfig::cert_hash] applies to WebTransport and
    /// native WSS, including when [RemoteTransport::Auto] falls back to WSS.
    pub fn dial(
        config: &transport::ConnectConfig,
        selection: RemoteTransport,
        session: ClientSession<R, P, NU, NX>,
    ) -> Self {
        amper_client_core::heap_scope!(Net);
        let transport = match selection {
            RemoteTransport::Auto => transport::connect(config),
            RemoteTransport::WebTransport => Box::new(transport::connect_webtransport(config)),
            RemoteTransport::WebSocket => Box::new(transport::connect_websocket(config)),
        };
        Self::connect(transport, session)
    }

    /// Drive the same authority and client paths in the frame loop with no platform IO.
    pub fn local(
        authority: LocalAuthority<R, P>,
        world: R,
        seat: Seat,
        seats: usize,
        config: SessionConfig,
        bounds: Bounds,
        netsim: Option<NetsimProfile>,
    ) -> Self {
        amper_client_core::heap_scope!(Net);
        assert!(usize::from(seat) < seats);
        let mut server = MemServer::for_attached_sessions();
        let profile = netsim.unwrap_or_default();
        let mut rng = Rng::new(u64::from(config.protocol.generation), u64::from(seat));
        let (conn, client) = server.connect_with(transport::MAX_DATAGRAM, move |packet| {
            if packet.channel.is_none() && rng.next_f32() < profile.loss {
                MemAction::Drop
            } else {
                MemAction::DeliverAfter(Duration::from_millis(u64::from(profile.latency_ms)))
            }
        });
        let session = ClientSession::new(config, Some((world, seat, seats)), bounds);
        let mut link = Self::connect(Box::new(client), session);
        link.practice = Some(Box::new(Practice {
            authority: ServerLoop::with_capacity(1),
            server,
            conn,
            seat,
            seats,
            pending: Some(authority),
        }));
        link
    }

    /// Inspect the underlying replication session without advancing it.
    pub fn session(&self) -> &ClientSession<R, P, NU, NX> {
        &self.session
    }
    /// Moves a spectator's camera focus; the server sends state near it first.
    /// No effect for a seated player.
    pub fn set_spectator_focus(&mut self, focus: amper_net::slots::QPos) {
        self.session.set_spectator_focus(focus);
    }
    /// Access the active connection for transport-specific operations.
    pub fn transport(&mut self) -> &mut dyn Transport {
        self.transport.as_mut()
    }
    /// Connection phase as of setup, reconnect or the most recent simulation.
    pub fn state(&self) -> LinkState {
        self.state
    }
    /// Latest transport, clock and correction measurements.
    pub fn stats(&self) -> &LinkStats {
        &self.stats
    }

    /// Advance the session and map frame input to each requested prediction tick, ignoring
    /// control payloads.
    ///
    /// # Panics
    ///
    /// Panics on the first local practice simulation if the match has more than 256 seats.
    pub fn simulate(
        &mut self,
        cx: &mut SimCx<'_>,
        map: &mut dyn FnMut(&TickInput<'_>) -> GameSample<R, P>,
    ) {
        self.simulate_with_control(cx, map, |_| {});
    }

    /// Advance local practice and the client session, forwarding control payloads and consuming
    /// latched edges only on the first sampled tick.
    ///
    /// # Panics
    ///
    /// Panics on the first local practice simulation if the match has more than 256 seats.
    pub fn simulate_with_control(
        &mut self,
        cx: &mut SimCx<'_>,
        map: &mut dyn FnMut(&TickInput<'_>) -> GameSample<R, P>,
        control: impl FnMut(&[u8]),
    ) {
        if let Ok(elapsed) = Duration::try_from_secs_f64(cx.time.now) {
            self.now = self.now.max(elapsed);
        }
        let now = self.now;
        if let Some(practice) = &mut self.practice {
            practice.server.advance_to(now);
            if let Some(local) = practice.pending.take() {
                let config = self.session.config();
                let mut authority = ServerMatch::new(
                    local.world,
                    local.replicator,
                    config.protocol.generation,
                    practice.seats,
                    now,
                );
                authority
                    .attach(practice.conn, practice.seat, config, now)
                    .expect("local seat is valid");
                assert!(practice.authority.insert(authority));
            }
            self.stats.authority_ticks +=
                practice
                    .authority
                    .pump(&mut practice.server, now, |_, _, _| {});
        }
        let mut first = true;
        self.stats.predicted_ticks = self.session.frame(
            self.transport.as_mut(),
            now,
            |tick| {
                let first_in_frame = std::mem::take(&mut first);
                // A frame that never samples a tick leaves the latch pending.
                let edges = if first_in_frame {
                    cx.input.tick_latch().consume()
                } else {
                    TickEdges::default()
                };
                map(&TickInput {
                    tick,
                    state: cx.input.state(),
                    edges,
                    aim_ground: cx.input.cursor_ground(),
                    device: cx.input.last_device(),
                    first_in_frame,
                })
            },
            control,
        );
        self.state = if let Some(close) = self.session.closed() {
            LinkState::Ended(if close.code == 0 {
                Ok(())
            } else {
                Err("match connection closed")
            })
        } else if self.session.flags().finished {
            LinkState::Ended(Ok(()))
        } else if self.session.clock().started() {
            LinkState::Live
        } else if self.state == LinkState::Reconnecting {
            LinkState::Reconnecting
        } else if self.transport.is_open() {
            LinkState::Joining
        } else {
            LinkState::Connecting
        };
        if amper_debug::active() {
            let stats = self.transport.stats();
            amper_debug::network(stats.bytes_sent, stats.bytes_received);
        }
        self.stats.rtt_ms = self
            .session
            .clock()
            .rtt()
            .map_or(0.0, |rtt| rtt.as_secs_f32() * 1000.0);
        self.stats.transport = Some(self.transport.kind());
        self.stats.clock_resyncs = self.session.clock().counters().resyncs;
        if let Some(predictor) = self.session.predictor() {
            self.stats.corrections_by_cause = predictor.counters().corrections_5cm;
            self.stats.snaps = predictor.counters().snaps;
        }
    }

    /// Invoke the presenter with the current replicated and predicted state.
    pub fn present(&mut self, presenter: &mut dyn Presenter<R, P, NU, NX>, cx: &mut PresentCx<'_>) {
        presenter.present(&self.view(), cx);
    }

    /// Pass the current match view and evaluated pose to the presenter.
    pub fn after_anim(
        &mut self,
        presenter: &mut dyn Presenter<R, P, NU, NX>,
        cx: &mut AfterAnimCx<'_>,
    ) {
        presenter.after_anim(&self.view(), cx);
    }

    /// Borrow presentation state without advancing the session. Local prediction is available
    /// only while the predictor has an accepted authoritative checkpoint.
    pub fn view(&self) -> MatchView<'_, R, P, NU, NX> {
        let clock = self.session.clock();
        let local = self
            .session
            .predictor()
            .filter(|predictor| predictor.authoritative_tick().is_some())
            .map(|predictor| {
                let offset = predictor.render_offset();
                LocalView {
                    world: predictor.world(),
                    seat: predictor.seat(),
                    prev: predictor.previous(),
                    curr: predictor.current(),
                    frac: local_fraction(clock.input(), predictor.world().tick()),
                    render_offset: [offset.x, offset.y],
                    reconciled: self.session.reconciled(),
                }
            });
        MatchView {
            render_tick: clock.render(),
            input_tick: clock.input(),
            remote: self.session.remote(),
            local,
            events: self.session.events(),
            predicted: self.session.predicted_events(),
            stats: &self.stats,
        }
    }
}

/// Dial a server, finish its join handshake, and build the session from the
/// seat the server assigns.
///
/// [`Join`] sends `Join` (with `body` after its version and kind bytes, for a
/// game whose join carries a room code or a digest), waits for `Welcome`, and
/// only then calls `session` with the seat, because prediction is per seat. It
/// then sends `Ready` and hands the connection over; anything the server sent
/// before that is replayed on the session's first frame, so a keyframe sent as
/// soon as the seat is known is not lost. The blocking wait limits this to
/// native hosts: a browser drives [`Join::poll`](amper_net::client::Join::poll)
/// itself, and a game that reads more than the seat out of its `Welcome` drives
/// [`Join`] and passes the transport to [`MatchLink::connect`].
///
/// The pin in [`transport::ConnectConfig::cert_hash`], if any, applies to
/// WebTransport and native WSS, including the [`RemoteTransport::Auto`] WSS
/// fallback, exactly as for [`MatchLink::dial`].
#[cfg(not(target_arch = "wasm32"))]
impl<R: Predicted, P: PredictReplication<R, NU, NX>, const NU: usize, const NX: usize>
    MatchLink<R, P, NU, NX>
{
    /// Wait for a seat assignment on a native connection and construct a session for that seat.
    ///
    /// # Errors
    ///
    /// Reports handshake failures, timeouts or failure to send readiness.
    pub fn join(
        config: &transport::ConnectConfig,
        selection: RemoteTransport,
        protocol: JoinProtocol,
        body: &[u8],
        timeout: Duration,
        session: impl FnOnce(Seat) -> ClientSession<R, P, NU, NX>,
    ) -> Result<Self, JoinError> {
        let transport = match selection {
            RemoteTransport::Auto => transport::connect(config),
            RemoteTransport::WebTransport => Box::new(transport::connect_webtransport(config)),
            RemoteTransport::WebSocket => Box::new(transport::connect_websocket(config)),
        };
        let mut join = Join::new(transport, protocol).with_body(body);
        let seat = join.wait(timeout)?;
        let transport = join.ready()?;
        Ok(Self::connect(transport, session(seat)))
    }
}

/// Turns a [`MatchView`] into draws and effects. The game implements this; the same methods
/// run for a remote match and for local practice.
pub trait Presenter<
    R: Predicted,
    P: PredictReplication<R, NU, NX>,
    const NU: usize = 128,
    const NX: usize = 128,
>
{
    /// Translate match state into scene submissions and animation commands.
    fn present(&mut self, view: &MatchView<'_, R, P, NU, NX>, cx: &mut PresentCx<'_>);
    /// React to evaluated animation sockets and events for the current match view.
    fn after_anim(&mut self, _view: &MatchView<'_, R, P, NU, NX>, _cx: &mut AfterAnimCx<'_>) {}
}

/// The replicated state for one presentation frame: interpolated remote entities, the local
/// predicted checkpoint pair, due events and link statistics.
pub struct MatchView<
    'a,
    R: Predicted,
    P: Replicate<R>,
    const NU: usize = 128,
    const NX: usize = 128,
> {
    /// Fractional tick for interpolating replicated entities.
    pub render_tick: f64,
    /// Fractional tick used for local input prediction.
    pub input_tick: f64,
    /// Remote entity history for sampling at the render tick.
    pub remote: &'a Remote<R, P, NU, NX>,
    /// Local prediction, absent without a predictor or when a missing checkpoint or bot takeover resets it.
    pub local: Option<LocalView<'a, R>>,
    /// Replicated events due for presentation.
    pub events: &'a [Due<P::Event>],
    /// Predicted events due for presentation.
    pub predicted: &'a [Due<R::Event>],
    /// Diagnostics sampled by the match driver.
    pub stats: &'a LinkStats,
}

// The input clock keeps advancing when the predictor runs out of checkpoints.
fn local_fraction(input: f64, current: Tick) -> f32 {
    if input >= f64::from(current) {
        return 1.;
    }
    let elapsed = input - f64::from(current.saturating_sub(1));
    (elapsed as f32).clamp(0., 1.0_f32.next_down())
}

#[test]
fn local_interpolation_holds_the_last_checkpoint_through_a_stall() {
    let current = 100 + amper_core::predictor::MAX_PENDING;
    let tick = f64::from(current);
    assert_eq!(local_fraction(tick - 1., current), 0.);
    assert_eq!(local_fraction(tick - 0.25, current), 0.75);
    assert_eq!(
        local_fraction(tick.next_down(), current),
        1.0_f32.next_down()
    );
    for elapsed in [0., 0.25, 0.99, 1., 1.25, 2., 60.] {
        assert_eq!(local_fraction(tick + elapsed, current), 1.);
    }
}

/// Predicted state for a local seat with an accepted authoritative checkpoint.
pub struct LocalView<'a, R: Predicted> {
    /// Current predicted simulation state.
    pub world: &'a R,
    /// Seat controlled by the local predictor.
    pub seat: Seat,
    /// Earlier interpolation sample, equal to `curr` after an authoritative restore until prediction advances.
    pub prev: &'a R::Checkpoint,
    /// Latest prediction checkpoint for interpolation.
    pub curr: &'a R::Checkpoint,
    /// Blend from the previous checkpoint to the current one, held at 1 when prediction stalls.
    pub frac: f32,
    /// Two-component predictor offset for smoothing visible corrections.
    pub render_offset: [f32; 2],
    /// Session reconciliation result when available.
    pub reconciled: Option<Reconciled>,
}

/// Frame controls paired with one prediction tick for game input mapping.
pub struct TickInput<'a> {
    /// Simulation tick for which the game must construct input.
    pub tick: Tick,
    /// Held controls and axes sampled for the whole frame.
    pub state: &'a ActionState,
    /// Latched presses and releases. Only the first sampled tick receives them.
    pub edges: TickEdges,
    /// Pointer projection on the ground plane when available.
    pub aim_ground: Option<Vec2>,
    /// Class of the last input device used.
    pub device: crate::input::DeviceClass,
    /// True for the only sample in this frame eligible to receive latched edges.
    pub first_in_frame: bool,
}

/// Account-backed Social page controller.
pub mod friends;
