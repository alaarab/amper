//! Aggregate server costs, wire traffic and prediction outcomes over a virtual match.

use amper_core::{Seat, Tick, predictor::PredictionCounters};
use amper_net::{
    client::{ClientCounters, clock::Clock},
    header::InputHeader,
    server::ConnectionCounters,
    transport::{Direction, MemPacket, TransportStats},
};
use serde::Serialize;
use std::{fmt, time::Duration};

/// Mean, nearest-rank percentiles and maximum in the sample units. Empty samples give all zeros.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Distribution {
    /// Arithmetic average across observations.
    pub mean: f64,
    /// Median using the lower middle observation for even counts.
    pub p50: f64,
    /// Value at or below which at least 95% of observations fall.
    pub p95: f64,
    /// Value at or below which at least 99% of observations fall.
    pub p99: f64,
    /// Largest observation including outliers.
    pub max: f64,
}

impl Distribution {
    pub(crate) fn new(values: &mut [f64]) -> Self {
        if values.is_empty() {
            return Self::default();
        }
        values.sort_unstable_by(f64::total_cmp);
        let count = values.len();
        let percentile = |p: usize| values[(count * p).div_ceil(100) - 1];
        Self {
            mean: values.iter().sum::<f64>() / count as f64,
            p50: percentile(50),
            p95: percentile(95),
            p99: percentile(99),
            max: values[count - 1],
        }
    }
}

pub(crate) struct PeerTrace {
    bytes_down: u64,
    snapshot_sizes: Vec<f64>,
    margin: [MarginWindow; 6],
    first_tick: Tick,
    inputs: Vec<Option<InputArrival>>,
    duplicate_samples: u64,
    pub lead: Vec<f64>,
    pub client_allocations: Option<u64>,
}

impl PeerTrace {
    /// Reserve history for a 60 Hz run plus one second of prediction.
    pub fn new(first_tick: Tick, duration: Duration, count_allocations: bool) -> Self {
        let ticks = (duration.as_micros() * 60).div_ceil(1_000_000) as usize;
        Self {
            bytes_down: 0,
            snapshot_sizes: Vec::new(),
            margin: Default::default(),
            first_tick,
            // Prediction can run up to one second ahead of the last server tick.
            inputs: vec![None; ticks + 60],
            duplicate_samples: 0,
            lead: Vec::new(),
            client_allocations: count_allocations.then_some(0),
        }
    }

    /// Keep the first delivery prediction for a tick and count repeated samples separately.
    pub fn record_input(&mut self, tick: Tick, expected_on_time: bool) {
        if let Some(index) = tick.checked_sub(self.first_tick)
            && let Some(input) = self.inputs.get_mut(index as usize)
        {
            if input.is_some() {
                self.duplicate_samples += 1;
            } else {
                *input = Some(InputArrival {
                    expected_on_time,
                    first_received: None,
                });
            }
        }
    }

    /// Stamp samples covered by this header with their first server arrival tick.
    pub fn record_delivery(&mut self, now: Tick, header: InputHeader) {
        for offset in 0..Tick::from(header.count) {
            let Some(index) = header
                .tick
                .checked_sub(offset)
                .and_then(|tick| tick.checked_sub(self.first_tick))
            else {
                break;
            };
            if let Some(Some(input)) = self.inputs.get_mut(index as usize) {
                input.first_received.get_or_insert(now);
            }
        }
    }

    fn input_delivery(&self, end_tick: Tick) -> InputDelivery {
        let mut counts = InputDelivery {
            duplicate_samples: self.duplicate_samples,
            ..InputDelivery::default()
        };
        for (index, input) in self.inputs.iter().enumerate() {
            let tick = self.first_tick + index as Tick;
            if tick >= end_tick {
                break;
            }
            if let Some(input) = input {
                match input.first_received {
                    Some(received) if received <= tick => {
                        counts.on_time += 1;
                        counts.unexpected_on_time += u64::from(!input.expected_on_time);
                    }
                    Some(_) => {
                        counts.late += 1;
                        counts.unexpected_late += u64::from(input.expected_on_time);
                    }
                    None => counts.not_received += 1,
                }
            }
        }
        counts
    }

    /// Count outgoing server bytes and sample datagram sizes before link impairments.
    pub fn record(&mut self, packet: &MemPacket<'_>) {
        if packet.direction == Direction::ToClient {
            self.bytes_down += packet.payload.len() as u64;
            if packet.channel.is_none() {
                self.snapshot_sizes.push(packet.payload.len() as f64);
            }
        }
    }

    /// Accumulate input margin in ticks by elapsed time since the first deadline.
    pub fn record_margin(&mut self, elapsed: Duration, margin: i8) {
        let index = (elapsed.as_millis() / 500).min(5) as usize;
        let window = &mut self.margin[index];
        window.samples += 1;
        window.in_target += u64::from((1..=2).contains(&margin));
        window.sum += i64::from(margin);
    }
}

#[derive(Clone, Copy)]
struct InputArrival {
    expected_on_time: bool,
    first_received: Option<Tick>,
}

/// First delivery for each sampled held input whose deadline elapsed in the run.
#[derive(Debug, Default, Serialize)]
pub struct InputDelivery {
    /// Samples first received on or before their intended tick.
    pub on_time: u64,
    /// Samples first received after their intended tick.
    pub late: u64,
    /// Samples with no observed arrival before the run ended.
    pub not_received: u64,
    /// Late samples the client expected to arrive on time.
    pub unexpected_late: u64,
    /// Timely samples the client expected to arrive late.
    pub unexpected_on_time: u64,
    /// Additional sampling calls for already tracked ticks, independent of network duplication.
    pub duplicate_samples: u64,
}

#[derive(Default)]
struct MarginWindow {
    samples: u64,
    in_target: u64,
    sum: i64,
}

/// Server input timing over a half-second window. The window starting at 2.5 seconds covers the
/// rest of the run.
#[derive(Debug, Serialize)]
pub struct InputMargin {
    /// Window start in seconds since the first server deadline.
    pub from_seconds: f64,
    /// Number of margin observations in this window.
    pub samples: u64,
    /// Average signed input margin in simulation ticks.
    pub mean_ticks: f64,
    /// Observations with a margin of one or two ticks.
    pub in_target: u64,
}

/// Server workload and per-seat network results for one simulation.
#[derive(Debug, Serialize)]
pub struct Report {
    /// Random seed used for the directional link streams.
    pub seed: u64,
    /// Configured virtual duration in seconds.
    pub seconds: f64,
    /// Fingerprint of datagram sends including connection, direction, virtual time and payload
    /// before simulated loss.
    pub datagram_hash: u64,
    /// Simulation steps executed by the authority.
    pub steps: u64,
    /// Scheduled ticks still unprocessed when the next tick became due.
    pub deadline_misses: u64,
    /// Steps the server left for later catch-up work.
    pub deferred_steps: u64,
    /// Times the server reset its schedule after missing a deadline by more than one second.
    pub stalls: u64,
    /// Allocation calls during server polling and advancement, or `None` without a probe.
    pub sim_allocations: Option<u64>,
    /// Wall-clock microseconds per step for polling and advancement, including allocation probes
    /// and excluding send queue draining. A zero-step update contributes its full duration.
    pub sim_tick_micros: Distribution,
    /// Results in the order the caller supplied client cases.
    pub clients: Vec<ClientReport>,
}

/// Traffic, clock accuracy and prediction results for one simulated client.
#[derive(Debug, Serialize)]
pub struct ClientReport {
    /// Player slot on the authority.
    pub seat: Seat,
    /// Configured client frames per virtual second.
    pub hz: u32,
    /// Server payload bytes sent toward this client before simulated loss.
    pub bytes_down: u64,
    /// Bytes sent by the client transport over the run.
    pub bytes_up: u64,
    /// Bytes the client transport actually received.
    pub bytes_down_received: u64,
    /// Server send rate in decimal kilobytes per virtual second.
    pub kb_per_second_down: f64,
    /// Client send rate in decimal kilobytes per virtual second.
    pub kb_per_second_up: f64,
    /// Distribution of outgoing server datagram sizes in bytes.
    pub snapshot_bytes: Distribution,
    /// Cumulative snapshot encoding cost by section, including fractional bytes.
    pub snapshot_sections_bytes: SectionBytes,
    /// Entity updates postponed by the replication budget.
    pub deferred_entities: u64,
    /// Presentation cues omitted by the server.
    pub dropped_cues: u64,
    /// Successful keyframe sends to this connection, including retransmissions.
    pub keyframes: u64,
    /// Total keyframe payload bytes sent, counting each retransmission again.
    pub keyframe_bytes: u64,
    /// Snapshots that could not fit the header and fixed data while leaving 200 bytes for the
    /// remaining sections.
    pub checkpoint_overflow: u64,
    /// Times snapshot body data exceeded its encoding budget.
    pub body_overflow: u64,
    /// Events successfully sent through the reliable overflow path. One oversized event can also
    /// force pending events onto this path.
    pub event_overflow: u64,
    /// Server ticks marked as using substitute input.
    pub substituted_ticks: u64,
    /// Ticks with no held sample and no substitution flag.
    pub unflagged_fallback_ticks: u64,
    /// Client clock observations by input margin in ticks. Index 32 means zero and the end bins
    /// include outliers.
    pub margin_histogram: Vec<u64>,
    /// Nonempty server margin windows in chronological order.
    pub margin_over_time: Vec<InputMargin>,
    /// Absolute server clock estimation error in ticks after a two-second warmup.
    pub clock_error_ticks: Distribution,
    /// Times the client clock resynchronized.
    pub clock_resyncs: u64,
    /// Mean extra input lead in ticks across feedback samples, or zero without feedback.
    pub reserve_ticks: f64,
    /// Client input time minus estimated server time in ticks after clock startup.
    pub lead_ticks: Distribution,
    /// First arrivals of sampled inputs compared with deadlines and predicted arrival times.
    pub input_delivery: InputDelivery,
    /// Allocation calls inside client frames, or `None` without a probe.
    pub client_allocations: Option<u64>,
    /// Remote unit and effect samples held at render time during interpolation.
    pub interpolation_holds: u64,
    /// Unit and effect entries marked stale across decoded snapshot views.
    pub stale_samples: u64,
    /// Client observations of missing snapshot baselines.
    pub missing_baselines: u64,
    /// Classified prediction errors strictly greater than five centimetres.
    pub corrections_5cm: Corrections,
    /// Reconciliations that snapped because of a discontinuity or an error above the snap distance.
    pub snaps: u64,
    /// Average ticks replayed per reconciliation, or zero without reconciliations.
    pub replay_ticks_mean: f64,
    /// Most ticks replayed in a single reconciliation.
    pub replay_ticks_max: u32,
    /// Fraction of reconciliations where the historical checkpoint matched and no blocking proxy
    /// moved. Zero if there were no reconciliations.
    pub checkpoint_match_rate: f64,
}

/// Total snapshot section sizes in bytes derived from bit counts across the run.
#[derive(Debug, Serialize)]
pub struct SectionBytes {
    /// Bytes used by snapshot headers.
    pub header: f64,
    /// Bytes spent on fixed snapshot data.
    pub fixed: f64,
    /// Bytes spent encoding replicated events.
    pub events: f64,
    /// Bytes spent encoding unit updates.
    pub units: f64,
    /// Bytes spent encoding effect updates.
    pub effects: f64,
    /// Bytes spent encoding presentation cues.
    pub cues: f64,
    /// Remaining snapshot bytes after subtracting all measured sections.
    pub padding: f64,
}

/// Attribution of prediction errors greater than five centimetres.
#[derive(Debug, Serialize)]
pub struct Corrections {
    /// Corrections the game’s policy attributed to substitute input.
    pub substituted: u64,
    /// Corrections attributed to external motion.
    pub external: u64,
    /// Corrections the game’s policy attributed to contact.
    pub contact: u64,
    /// Corrections without an identified cause.
    pub unexplained: u64,
    /// Corrections won by `substituted` that also carried the `contact` hint.
    pub substituted_contact: u64,
}

impl Corrections {
    /// Count corrections other than external motion, counting overlapping substitution and
    /// contact only once.
    pub fn own_motion(&self) -> u64 {
        self.substituted + self.contact + self.unexplained
    }
}

impl ClientReport {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_session(
        seat: Seat,
        hz: u32,
        stats: TransportStats,
        trace: &mut PeerTrace,
        mut error: Vec<f64>,
        clock: &Clock,
        client: &ClientCounters,
        prediction: PredictionCounters,
        server: &ConnectionCounters,
        duration: Duration,
        end_tick: Tick,
    ) -> Self {
        let clock_counters = clock.counters();
        let [substituted, external, contact, unexplained] = prediction.corrections_5cm;
        let snapshot_sizes = Distribution::new(&mut trace.snapshot_sizes);
        let seconds = duration.as_secs_f64().max(f64::MIN_POSITIVE);
        let [header, fixed, events, units, effects, cues] =
            server.section_bits.map(|bits| bits as f64 / 8.0);
        Self {
            seat,
            hz,
            bytes_down: trace.bytes_down,
            bytes_down_received: stats.bytes_received,
            bytes_up: stats.bytes_sent,
            kb_per_second_down: trace.bytes_down as f64 / (1000.0 * seconds),
            kb_per_second_up: stats.bytes_sent as f64 / (1000.0 * seconds),
            snapshot_bytes: snapshot_sizes,
            snapshot_sections_bytes: SectionBytes {
                header,
                fixed,
                events,
                units,
                effects,
                cues,
                padding: server.snapshot_bytes as f64
                    - header
                    - fixed
                    - events
                    - units
                    - effects
                    - cues,
            },
            deferred_entities: server.deferred,
            dropped_cues: server.cues_dropped,
            keyframes: server.keyframes,
            keyframe_bytes: server.keyframe_bytes,
            checkpoint_overflow: server.checkpoint_overflow,
            body_overflow: server.body_overflow,
            event_overflow: server.event_overflow,
            substituted_ticks: server.substituted,
            unflagged_fallback_ticks: server.unflagged_fallbacks,
            margin_histogram: clock_counters.margin.to_vec(),
            margin_over_time: trace
                .margin
                .iter()
                .enumerate()
                .filter(|(_, window)| window.samples != 0)
                .map(|(index, window)| InputMargin {
                    from_seconds: index as f64 * 0.5,
                    samples: window.samples,
                    mean_ticks: window.sum as f64 / window.samples as f64,
                    in_target: window.in_target,
                })
                .collect(),
            clock_error_ticks: Distribution::new(&mut error),
            clock_resyncs: clock_counters.resyncs,
            reserve_ticks: clock_counters.reserve_sum
                / clock_counters.reserve_samples.max(1) as f64,
            lead_ticks: Distribution::new(&mut trace.lead),
            input_delivery: trace.input_delivery(end_tick),
            client_allocations: trace.client_allocations,
            interpolation_holds: client.interpolation.holds,
            stale_samples: client.interpolation.stale_samples,
            missing_baselines: client.missing_baseline,
            corrections_5cm: Corrections {
                substituted,
                external,
                contact,
                unexplained,
                substituted_contact: prediction.substituted_contact,
            },
            snaps: prediction.snaps,
            replay_ticks_mean: prediction.replay_ticks as f64 / prediction.reconciles.max(1) as f64,
            replay_ticks_max: prediction.replay_max,
            checkpoint_match_rate: prediction.checkpoint_matches as f64
                / prediction.reconciles.max(1) as f64,
        }
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "seed {} | {:.2} s | {} ticks | datagrams {:016x}",
            self.seed, self.seconds, self.steps, self.datagram_hash
        )?;
        writeln!(
            f,
            "seat  Hz     down B       up B     down kB/s  snapshot p95 B  corrections  external  clock p99 ticks"
        )?;
        for client in &self.clients {
            writeln!(
                f,
                "{:>4} {:>3} {:>10} {:>10} {:>13.3} {:>15.0} {:>12} {:>9} {:>16.3}",
                client.seat,
                client.hz,
                client.bytes_down,
                client.bytes_up,
                client.kb_per_second_down,
                client.snapshot_bytes.p95,
                client.corrections_5cm.own_motion(),
                client.corrections_5cm.external,
                client.clock_error_ticks.p99,
            )?;
        }
        write!(f, "sim tick p99 {:.2} µs", self.sim_tick_micros.p99)?;
        if let Some(allocations) = self.sim_allocations {
            write!(f, " | sim allocations {allocations}")?;
        }
        Ok(())
    }
}
