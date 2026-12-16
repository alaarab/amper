//! Per-direction packet scheduling and reproducible network conditions.

use amper_core::{Rng, det};
use amper_net::transport::{
    Channel, Direction, MemAction, MemPacket, MemTransport, Received, SendError, Transport,
    TransportKind, TransportStats,
};
use std::time::Duration;

pub(crate) struct ClientLink {
    memory: MemTransport,
    kind: TransportKind,
}

impl ClientLink {
    /// Present the memory transport as WebSocket for ordered traffic or WebTransport otherwise.
    pub fn new(memory: MemTransport, ordered: bool) -> Self {
        let kind = if ordered {
            TransportKind::WebSocket
        } else {
            TransportKind::WebTransport
        };
        Self { memory, kind }
    }
}

impl Transport for ClientLink {
    fn kind(&self) -> TransportKind {
        self.kind
    }

    fn is_open(&self) -> bool {
        self.memory.is_open()
    }

    fn max_datagram(&self) -> usize {
        self.memory.max_datagram()
    }

    fn send_datagram(&mut self, payload: &[u8]) -> Result<(), SendError> {
        self.memory.send_datagram(payload)
    }

    fn send_frame(&mut self, channel: Channel, payload: &[u8]) -> Result<(), SendError> {
        self.memory.send_frame(channel, payload)
    }

    fn poll(&mut self, sink: &mut dyn FnMut(Received<'_>)) {
        self.memory.poll(sink);
    }

    fn poll_timed(&mut self, sink: &mut dyn FnMut(Received<'_>, Duration)) {
        self.memory.poll_timed(sink);
    }

    fn stats(&self) -> TransportStats {
        TransportStats {
            kind: self.kind,
            ..self.memory.stats()
        }
    }

    fn close(&mut self, code: u16, reason: &str) {
        self.memory.close(code, reason);
    }

    fn set_keepalive(&mut self, payload: &[u8]) {
        self.memory.set_keepalive(payload);
    }

    fn set_keepalive_limit(&mut self, limit: Duration) {
        self.memory.set_keepalive_limit(limit);
    }

    fn set_keepalive_interval(&mut self, interval: Duration) {
        self.memory.set_keepalive_interval(interval);
    }

    fn set_unpolled_frame_cap(&mut self, bytes: usize) {
        self.memory.set_unpolled_frame_cap(bytes);
    }
}

/// Random adjustment to one-way latency before rounding and clamping transit time to zero or
/// above.
#[derive(Clone, Copy, Debug, Default)]
pub enum Jitter {
    /// Keep the base transit time constant.
    #[default]
    None,
    /// Sample a uniform offset from `-micros` inclusive to `+micros` exclusive before rounding.
    /// Zero gives no offset.
    Uniform {
        /// Maximum absolute offset in microseconds.
        micros: u32,
    },
    /// Add a zero-mean Gaussian offset.
    Normal {
        /// Standard deviation of the offset in microseconds.
        sigma_micros: u32,
    },
    /// Occasionally add a delay between half and all of the configured maximum.
    Bursts {
        /// Chance per packet of extra delay, from 0 to 1.
        probability: f32,
        /// Upper bound on the added delay in microseconds.
        micros: u32,
    },
}

/// Packet loss model. Lost reliable traffic incurs retransmission delay.
#[derive(Clone, Copy, Debug, Default)]
pub enum Loss {
    /// Disable random loss while keeping queue and size limits.
    #[default]
    None,
    /// Draw independently for each packet.
    Bernoulli(
        /// Per-packet loss probability from 0 to 1.
        f32,
    ),
    /// Switch between good and bad conditions before each loss draw, starting in the good state.
    GilbertElliott {
        /// Probability from 0 to 1 of switching from good to bad.
        enter_bad: f32,
        /// Probability from 0 to 1 of switching from bad to good.
        leave_bad: f32,
        /// Loss probability from 0 to 1 while conditions are good.
        good_loss: f32,
        /// Loss probability from 0 to 1 while conditions are bad.
        bad_loss: f32,
    },
}

/// Token bucket that delays traffic once its byte credit runs out.
#[derive(Clone, Copy, Debug)]
pub struct Bandwidth {
    /// Credit replenishment rate in bytes per second, with zero treated as one.
    pub bytes_per_second: u32,
    /// Initial and maximum credit available for immediate transmission, in bytes.
    pub burst_bytes: u32,
    /// Drop a datagram if sending it would exceed this many bytes of debt.
    pub queue_bytes: u32,
}

/// Impairments applied independently to one direction of each simulated connection.
#[derive(Clone, Copy, Debug)]
pub struct DirectionConfig {
    /// Base one-way transit time in microseconds before jitter and queuing.
    pub latency_micros: u32,
    /// Variation applied to each packet's transit time.
    pub jitter: Jitter,
    /// Random drops or retransmission delays applied after queue admission.
    pub loss: Loss,
    /// Probability from 0 to 1 of delaying an unordered datagram so another can overtake it.
    pub reorder: f32,
    /// Maximum extra reordering delay in microseconds. Zero disables this delay, but jitter can
    /// still reorder datagrams.
    pub reorder_micros: u32,
    /// Probability from 0 to 1 of scheduling a duplicate unordered datagram 1 to 10,000
    /// microseconds after the first scheduled arrival. The duplicate needs a free inbox slot.
    pub duplication: f32,
    /// Optional throughput and queue limits shared by frames and datagrams.
    pub bandwidth: Option<Bandwidth>,
    /// Largest datagram payload admitted in bytes. Larger datagrams are dropped.
    pub mtu: usize,
    /// An ordered TCP connection with this retransmit timeout, plus the configured RTT.
    pub tcp_rto_micros: Option<u32>,
}

impl Default for DirectionConfig {
    fn default() -> Self {
        Self {
            latency_micros: 0,
            jitter: Jitter::None,
            loss: Loss::None,
            reorder: 0.0,
            reorder_micros: 0,
            duplication: 0.0,
            bandwidth: None,
            mtu: 1100,
            tcp_rto_micros: None,
        }
    }
}

/// Named link profiles accepted by the network simulation command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    /// Lossless local link with 1 ms one-way latency.
    Lan,
    /// Low-loss link with 20 ms base latency each way and 0.1% loss.
    Good,
    /// Verification profile with 50 ms one-way latency, 5 ms jitter and 1% loss.
    M2Gate,
    /// Wireless link with 30 ms base latency, ±20 ms uniform jitter, burst loss and a 0.5%
    /// chance of reordering delay.
    Wifi,
    /// Stress profile with 100 ms one-way latency, 5% loss, duplication and reordering.
    Bad,
    /// Ordered stream with M2 gate conditions and a 200 ms retransmission timeout.
    WsFallback,
}

impl Preset {
    /// Recognize `lan`, `good`, `m2-gate`, `wifi`, `bad` or `ws-fallback` exactly, yielding
    /// `None` for other names.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "lan" => Self::Lan,
            "good" => Self::Good,
            "m2-gate" => Self::M2Gate,
            "wifi" => Self::Wifi,
            "bad" => Self::Bad,
            "ws-fallback" => Self::WsFallback,
            _ => return None,
        })
    }

    /// Expand the profile into settings for one direction, ready for per-link adjustments.
    pub fn direction(self) -> DirectionConfig {
        let (one_way, jitter, loss, reorder, duplication, tcp_rto_micros) = match self {
            Self::Lan => (1, 0, Loss::None, 0.0, 0.0, None),
            Self::Good => (20, 2, Loss::Bernoulli(0.001), 0.0, 0.0, None),
            Self::M2Gate => (50, 5, Loss::Bernoulli(0.01), 0.0, 0.0, None),
            Self::Wifi => (
                30,
                20,
                Loss::GilbertElliott {
                    enter_bad: 0.005,
                    leave_bad: 0.245,
                    good_loss: 0.0,
                    bad_loss: 1.0,
                },
                0.005,
                0.0,
                None,
            ),
            Self::Bad => (100, 40, Loss::Bernoulli(0.05), 0.01, 0.01, None),
            Self::WsFallback => (50, 5, Loss::Bernoulli(0.01), 0.0, 0.0, Some(200_000)),
        };
        DirectionConfig {
            latency_micros: one_way * 1000,
            jitter: if jitter == 0 {
                Jitter::None
            } else {
                Jitter::Uniform {
                    micros: jitter * 1000,
                }
            },
            loss,
            reorder,
            reorder_micros: jitter * 2000,
            duplication,
            tcp_rto_micros,
            ..DirectionConfig::default()
        }
    }
}

pub(crate) struct Link {
    config: DirectionConfig,
    rng: Rng,
    bad: bool,
    next_ordered: u64,
    credit: i128,
    last_send: u64,
    rtt_micros: u64,
}

impl Link {
    /// Seed one direction with full burst credit and use both base latencies for retransmission
    /// timing.
    pub fn new(config: DirectionConfig, other: DirectionConfig, seed: u64, stream: u64) -> Self {
        Self {
            config,
            rng: Rng::new(seed, stream),
            bad: false,
            next_ordered: 0,
            credit: config
                .bandwidth
                .map_or(0, |bandwidth| i128::from(bandwidth.burst_bytes) * 1_000_000),
            last_send: 0,
            rtt_micros: u64::from(config.latency_micros) + u64::from(other.latency_micros),
        }
    }

    /// Apply size, queue, loss and ordering rules to decide whether the transport should drop,
    /// delay or duplicate this packet.
    ///
    /// # Panics
    ///
    /// Panics in checked builds if a bandwidth-limited link receives decreasing send times
    /// within the queue model.
    pub fn action(&mut self, packet: &MemPacket<'_>) -> MemAction {
        let datagram = packet.channel.is_none();
        if datagram && packet.payload.len() > self.config.mtu {
            return MemAction::Drop;
        }
        let now = packet.now.as_micros() as u64;
        let Some(queue) = self.queue_delay(now, packet.payload.len(), datagram) else {
            return MemAction::Drop;
        };
        let mut delay = self.transit() + queue;
        let loss = self.loss();
        let tcp = self.config.tcp_rto_micros;
        if loss {
            if let Some(rto) = tcp {
                delay += self.rtt_micros + u64::from(rto);
            } else if datagram {
                return MemAction::Drop;
            } else {
                delay += self.rtt_micros;
            }
        }
        if tcp.is_some() {
            // Use distinct arrival times for TCP messages so all logical channels share a single byte stream.
            let arrival = (now + delay).max(self.next_ordered);
            self.next_ordered = arrival + 1;
            return MemAction::DeliverAfter(Duration::from_micros(arrival - now));
        }
        if datagram && self.rng.next_f32() < self.config.reorder && self.config.reorder_micros > 0 {
            delay += u64::from(self.rng.below(self.config.reorder_micros)) + 1;
        }
        let first = Duration::from_micros(delay);
        if datagram && self.rng.next_f32() < self.config.duplication {
            return MemAction::Duplicate {
                first,
                second: first + Duration::from_micros(u64::from(self.rng.below(10_000)) + 1),
            };
        }
        MemAction::DeliverAfter(first)
    }

    fn transit(&mut self) -> u64 {
        let jitter = match self.config.jitter {
            Jitter::None => 0.0,
            Jitter::Uniform { micros } => {
                (2.0 * f64::from(self.rng.next_f32()) - 1.0) * f64::from(micros)
            }
            Jitter::Normal { sigma_micros } => {
                let radius = det::sqrt(-2.0 * det::ln(1.0 - self.rng.next_f32()));
                let angle = std::f32::consts::TAU * self.rng.next_f32();
                f64::from(radius * det::cos(angle)) * f64::from(sigma_micros)
            }
            Jitter::Bursts {
                probability,
                micros,
            } => {
                if self.rng.next_f32() < probability {
                    f64::from(micros) * (0.5 + f64::from(self.rng.next_f32()) * 0.5)
                } else {
                    0.0
                }
            }
        };
        (f64::from(self.config.latency_micros) + jitter)
            .max(0.0)
            .round() as u64
    }

    fn loss(&mut self) -> bool {
        match self.config.loss {
            Loss::None => false,
            Loss::Bernoulli(probability) => self.rng.next_f32() < probability,
            Loss::GilbertElliott {
                enter_bad,
                leave_bad,
                good_loss,
                bad_loss,
            } => {
                if self.bad {
                    self.bad = self.rng.next_f32() >= leave_bad;
                } else {
                    self.bad = self.rng.next_f32() < enter_bad;
                }
                self.rng.next_f32() < if self.bad { bad_loss } else { good_loss }
            }
        }
    }

    fn queue_delay(&mut self, now: u64, len: usize, datagram: bool) -> Option<u64> {
        let Some(bandwidth) = self.config.bandwidth else {
            return Some(0);
        };
        let rate = i128::from(bandwidth.bytes_per_second.max(1));
        self.credit = (self.credit + i128::from(now - self.last_send) * rate)
            .min(i128::from(bandwidth.burst_bytes) * 1_000_000);
        self.last_send = now;
        let remaining = self.credit - len as i128 * 1_000_000;
        if datagram && remaining < -i128::from(bandwidth.queue_bytes) * 1_000_000 {
            return None;
        }
        self.credit = remaining;
        let debt = (-remaining).max(0);
        Some(((debt + rate - 1) / rate) as u64)
    }
}

pub(crate) fn direction_index(direction: Direction) -> usize {
    match direction {
        Direction::ToServer => 0,
        Direction::ToClient => 1,
    }
}
