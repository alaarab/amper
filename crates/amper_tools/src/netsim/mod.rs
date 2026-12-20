//! Deterministic virtual-time network simulation for a real match and client sessions.

pub mod allocations;
mod demo;
mod latency;
mod link;
mod report;
mod staging;

pub use demo::run_demo;
pub use latency::{LatencyReport, LatencySetup, run_latency};
pub use link::{Bandwidth, DirectionConfig, Jitter, Loss, Preset};
pub use report::{ClientReport, Corrections, Distribution, InputDelivery, Report, SectionBytes};

use allocations::AllocationProbe;
use amper_core::{Hasher64, Predicted, Seat, Tick, predictor::MAX_PENDING};
use amper_net::{
    client::{ClientSession, GameSample},
    replicate::PredictReplication,
    server::ServerMatch,
    transport::{MAX_DATAGRAM, MemServer, Transport},
};
use link::{ClientLink, Link, direction_index};
use report::PeerTrace;
use staging::Staging;
use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::BinaryHeap,
    rc::Rc,
    time::{Duration, Instant},
};

/// Virtual clock limit, link conditions and optional instrumentation shared by all clients in
/// [`run`].
#[derive(Clone, Copy)]
pub struct Config {
    /// Reuse this seed to reproduce the random stream for each seat and direction.
    pub seed: u64,
    /// Exclusive end time on the virtual clock, truncated to microseconds.
    pub duration: Duration,
    /// Client-to-server settings followed by server-to-client settings.
    pub directions: [DirectionConfig; 2],
    /// Optional hooks around server polls and advances and individual client frames.
    pub allocations: Option<AllocationProbe>,
}

impl Config {
    /// Start both directions with the same link profile and allocation counting disabled.
    pub fn preset(preset: Preset, seed: u64, duration: Duration) -> Self {
        Self {
            seed,
            duration,
            directions: [preset.direction(); 2],
            allocations: None,
        }
    }

    /// Edit the path carrying client input to the authority.
    pub fn uplink(&mut self) -> &mut DirectionConfig {
        &mut self.directions[0]
    }
    /// Edit the path carrying snapshots and reliable updates to clients.
    pub fn downlink(&mut self) -> &mut DirectionConfig {
        &mut self.directions[1]
    }
}

/// A player session and its input source, scheduled independently of other clients in [`run`].
pub struct ClientCase<
    R: Predicted,
    P: PredictReplication<R, NU, NX>,
    const NU: usize = 128,
    const NX: usize = 128,
> {
    /// Authority seat to attach using this session's generation.
    pub seat: Seat,
    /// Client frames per virtual second, from 1 through 1,000,000.
    pub hz: u32,
    /// Prediction and replication state advanced on each client frame.
    pub session: ClientSession<R, P, NU, NX>,
    /// Produce held input and commands for each tick requested by prediction.
    pub input: Box<dyn FnMut(Tick) -> GameSample<R, P>>,
}

struct Client<C> {
    case: C,
    conn: amper_net::transport::ConnId,
    transport: ClientLink,
    trace: Rc<RefCell<PeerTrace>>,
    clock_error: Vec<f64>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Task {
    Server,
    Client { index: usize, frame: u64 },
}

/// Run a scenario with caller-provided rules and held/command samples. A journal
/// adapter can supply the sample closure without changing the network model.
/// The observer sees each completed client frame at its virtual timestamp.
///
/// # Panics
///
/// Panics if a client rate falls outside 1 through 1,000,000 Hz, the authority cannot attach a seat
/// and session, or the memory server clock is ahead of the first scheduled task.
#[allow(clippy::disallowed_methods)] // Time is used only to report wall-clock cost.
pub fn run<R: Predicted, P: PredictReplication<R, NU, NX>, const NU: usize, const NX: usize>(
    mut memory: MemServer,
    mut match_loop: ServerMatch<R, P, NU, NX>,
    cases: Vec<ClientCase<R, P, NU, NX>>,
    config: Config,
    mut observe: impl FnMut(Seat, Duration, &ClientSession<R, P, NU, NX>),
) -> Report {
    let hash = Rc::new(RefCell::new(Hasher64::new()));
    let end = config.duration.as_micros() as u64;
    let mut clients = Vec::with_capacity(cases.len());
    let mut queue = BinaryHeap::new();
    let mut sequence = 0;
    let mut schedule = |queue: &mut BinaryHeap<_>, micros, task| {
        if micros < end {
            queue.push(Reverse((micros, sequence, task)));
            sequence += 1;
        }
    };
    let first_deadline = match_loop.next_deadline().as_micros() as u64;
    let first_tick = match_loop.world().tick();
    schedule(&mut queue, first_deadline, Task::Server);
    for (index, case) in cases.into_iter().enumerate() {
        assert!(case.hz > 0 && case.hz <= 1_000_000);
        let trace = Rc::new(RefCell::new(PeerTrace::new(
            first_tick,
            config.duration,
            config.allocations.is_some(),
        )));
        let sent = trace.clone();
        let hash = hash.clone();
        let [up, down] = config.directions;
        let stream = u64::from(case.seat) * 2;
        let mut links = [
            Link::new(up, down, config.seed, stream),
            Link::new(down, up, config.seed, stream + 1),
        ];
        let (conn, mut transport) = memory.connect_attached_with(MAX_DATAGRAM, move |packet| {
            if packet.channel.is_none() {
                let direction = direction_index(packet.direction);
                let mut hash = hash.borrow_mut();
                hash.u64(packet.conn.0);
                hash.u64(direction as u64);
                hash.u64(packet.now.as_micros() as u64);
                hash.bytes(packet.payload);
            }
            sent.borrow_mut().record(&packet);
            links[direction_index(packet.direction)].action(&packet)
        });
        let ordered = up.tcp_rto_micros.is_some() || down.tcp_rto_micros.is_some();
        if !ordered {
            let rtt = u64::from(up.latency_micros) + u64::from(down.latency_micros);
            transport.set_rtt(Duration::from_micros(rtt));
        }
        match_loop
            .attach(
                conn,
                case.seat,
                case.session.config(),
                Duration::from_micros(first_deadline),
            )
            .expect("netsim seat and session generation must match the authority");
        schedule(&mut queue, first_deadline, Task::Client { index, frame: 0 });
        clients.push(Client {
            case,
            conn,
            transport: ClientLink::new(transport, ordered),
            trace,
            clock_error: Vec::new(),
        });
    }

    let mut staged = Staging::new(memory, clients.len());
    for client in &clients {
        staged.trace_input(
            client.conn,
            client.case.session.config().protocol,
            client.trace.clone(),
        );
    }
    let mut tick_time = Vec::new();
    let mut allocations = config.allocations.map(|_| 0);
    match_loop.shadow_decode(true);
    while let Some(Reverse((micros, _, task))) = queue.pop() {
        let now = Duration::from_micros(micros);
        staged.server.advance_to(now);
        match task {
            Task::Server => {
                let start = Instant::now();
                staged.tick = match_loop.world().tick();
                if let Some(probe) = config.allocations {
                    (probe.begin)();
                }
                match_loop.poll(&mut staged, now, |_, _, _| {});
                let steps = match_loop.advance(&mut staged, now);
                if let Some(probe) = config.allocations {
                    *allocations.as_mut().expect("allocation probe enabled") += (probe.end)();
                }
                tick_time
                    .push(start.elapsed().as_secs_f64() * 1_000_000.0 / f64::from(steps.max(1)));
                for client in clients.iter().filter(|_| steps != 0) {
                    if let Some(margin) = match_loop
                        .connection_counters(client.case.seat)
                        .and_then(|counters| counters.input_margin)
                    {
                        client.trace.borrow_mut().record_margin(
                            now.saturating_sub(Duration::from_micros(first_deadline)),
                            margin,
                        );
                    }
                }
                staged.flush();
                schedule(
                    &mut queue,
                    match_loop.next_deadline().as_nanos().div_ceil(1000) as u64,
                    Task::Server,
                );
            }
            Task::Client { index, frame } => {
                let client = &mut clients[index];
                let mut sampled = [None; MAX_PENDING as usize];
                let mut ticks = sampled.iter_mut();
                if let Some(probe) = config.allocations {
                    (probe.begin)();
                }
                client.case.session.frame(
                    &mut client.transport,
                    now,
                    |tick| {
                        *ticks.next().expect("prediction is bounded by MAX_PENDING") = Some(tick);
                        (client.case.input)(tick)
                    },
                    |_| {},
                );
                if let Some(probe) = config.allocations {
                    *client
                        .trace
                        .borrow_mut()
                        .client_allocations
                        .as_mut()
                        .expect("allocation probe enabled") += (probe.end)();
                }
                let clock = client.case.session.clock();
                let arrival = clock.input_arrival_tick();
                let mut trace = client.trace.borrow_mut();
                for tick in sampled.into_iter().flatten() {
                    trace.record_input(tick, tick >= arrival);
                }
                if clock.started() {
                    trace.lead.push(clock.input() - clock.server());
                }
                observe(client.case.seat, now, &client.case.session);
                if client.case.session.clock().started() && micros - first_deadline >= 2_000_000 {
                    let server = f64::from(first_tick)
                        + 1.0
                        + (micros - first_deadline) as f64 * 60.0 / 1_000_000.0;
                    client
                        .clock_error
                        .push((client.case.session.clock().server() - server).abs());
                }
                let next =
                    first_deadline + ((frame + 1) * 1_000_000).div_ceil(u64::from(client.case.hz));
                schedule(
                    &mut queue,
                    next,
                    Task::Client {
                        index,
                        frame: frame + 1,
                    },
                );
            }
        }
    }

    let reports = clients
        .into_iter()
        .map(|client| {
            let stats = match_loop
                .connection_counters(client.case.seat)
                .expect("attached netsim seat");
            let prediction = client
                .case
                .session
                .predictor()
                .map(|p| *p.counters())
                .unwrap_or_default();
            ClientReport::from_session(
                client.case.seat,
                client.case.hz,
                client.transport.stats(),
                &mut client.trace.borrow_mut(),
                client.clock_error,
                client.case.session.clock(),
                client.case.session.counters(),
                prediction,
                stats,
                config.duration,
                match_loop.world().tick(),
            )
        })
        .collect();

    Report {
        seed: config.seed,
        seconds: config.duration.as_secs_f64(),
        datagram_hash: hash.borrow().finish(),
        steps: match_loop.counters().steps,
        deadline_misses: match_loop.counters().deadline_misses,
        deferred_steps: match_loop.counters().deferred_steps,
        stalls: match_loop.counters().stalls,
        sim_allocations: allocations,
        sim_tick_micros: Distribution::new(&mut tick_time),
        clients: reports,
    }
}
