//! One monotonic server estimate, with independently slewed input and render clocks.

use super::delivery::Delivery;
use crate::transport::TransportKind;
use amper_core::Tick;
use std::time::Duration;

pub const TICK_HZ: f64 = 60.0;
const MIN_DELAY: f64 = 4.0;
const SAMPLE_CAPACITY: usize = 128;
const CLOCK_WINDOW: Duration = Duration::from_secs(2);
const STREAM_LEAD_CAP_TICKS: f64 = 16.0;
const MAX_FRAME_LEAD_TICKS: f64 = 8.0;
const INTERVAL_GAPS: usize = 16;

/// The lower bound of the interpolation delay `D` (netcode spec 5.6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum DelayFloor {
    /// Four ticks at any snapshot rate.
    #[default]
    Fixed,
    /// One tick more than the observed snapshot interval, and at least two:
    /// two ticks at 60 Hz snapshots, three at 30 Hz. Four until an interval
    /// has been observed.
    SnapshotInterval,
}

#[derive(Clone, Copy, Debug)]
pub struct ClockCounters {
    pub resyncs: u64,
    pub reserve_sum: f64,
    pub reserve_samples: u64,
    pub margin: [u64; 64],
}

pub struct Clock {
    samples: [Option<(Duration, f64)>; SAMPLE_CAPACITY],
    sample_index: usize,
    last: Option<Duration>,
    awaiting_rtt: bool,
    server: f64,
    input: f64,
    render: f64,
    delay: f64,
    reserve: f64,
    frame_lead: f64,
    echo_rtt: Option<f64>,
    previous_rtt: Option<f64>,
    transport_rtt: Option<f64>,
    jitter: f64,
    delivery: Delivery,
    last_feedback_tick: Option<Tick>,
    last_increase: Option<Duration>,
    recovering: bool,
    high_margin: Option<Duration>,
    floor: DelayFloor,
    last_tick: Option<Tick>,
    gaps: [Tick; INTERVAL_GAPS],
    gap_index: usize,
    counters: ClockCounters,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            samples: [None; SAMPLE_CAPACITY],
            sample_index: 0,
            last: None,
            awaiting_rtt: false,
            server: 0.0,
            input: 0.0,
            render: 0.0,
            delay: MIN_DELAY,
            reserve: 2.0,
            frame_lead: 0.0,
            echo_rtt: None,
            previous_rtt: None,
            transport_rtt: None,
            jitter: 0.0,
            delivery: Delivery::default(),
            last_feedback_tick: None,
            last_increase: None,
            recovering: false,
            high_margin: None,
            floor: DelayFloor::Fixed,
            last_tick: None,
            gaps: [0; INTERVAL_GAPS],
            gap_index: 0,
            counters: ClockCounters {
                resyncs: 0,
                reserve_sum: 0.0,
                reserve_samples: 0,
                margin: [0; 64],
            },
        }
    }
}

impl Clock {
    pub(crate) fn reset(&mut self) {
        *self = Self {
            counters: self.counters,
            floor: self.floor,
            ..Self::default()
        };
    }

    /// Chooses the interpolation delay floor. The default is [DelayFloor::Fixed].
    pub fn set_delay_floor(&mut self, floor: DelayFloor) {
        self.floor = floor;
    }

    /// The floor chosen with [Clock::set_delay_floor].
    pub fn delay_floor(&self) -> DelayFloor {
        self.floor
    }

    /// The smallest tick gap between the last 16 newer snapshots: the
    /// server's snapshot interval for this seat, unaffected by losses.
    pub fn snapshot_interval(&self) -> Option<Tick> {
        self.gaps.iter().copied().filter(|&gap| gap != 0).min()
    }

    fn min_delay(&self) -> f64 {
        match (self.floor, self.snapshot_interval()) {
            (DelayFloor::SnapshotInterval, Some(interval)) => {
                f64::from(interval.saturating_add(1).max(2))
            }
            _ => MIN_DELAY,
        }
    }

    pub fn started(&self) -> bool {
        self.last.is_some()
    }
    pub fn server(&self) -> f64 {
        self.server
    }
    pub fn input(&self) -> f64 {
        self.input
    }
    /// Fraction of the current input tick for local presentation, in `[0, 1)`.
    pub fn input_fraction(&self) -> f32 {
        // Rounding to f32 must not reach the next tick before prediction does.
        self.input.fract().min(f64::from(1.0_f32.next_down())) as f32
    }
    pub fn render(&self) -> f64 {
        self.render
    }
    pub fn delay(&self) -> f64 {
        self.delay
    }
    pub fn reserve(&self) -> f64 {
        self.reserve
    }
    pub fn counters(&self) -> &ClockCounters {
        &self.counters
    }

    /// The most recent snapshot sample, for tests that assert which time it used.
    #[cfg(test)]
    pub(crate) fn last_sample(&self) -> Option<(Duration, f64)> {
        self.samples[(self.sample_index + SAMPLE_CAPACITY - 1) % SAMPLE_CAPACITY]
    }

    /// The most recent raw echo sample, for tests that assert what was fed in.
    #[cfg(test)]
    pub(crate) fn last_echo(&self) -> Option<Duration> {
        self.previous_rtt.map(Duration::from_secs_f64)
    }

    pub fn rtt(&self) -> Option<Duration> {
        match (self.echo_rtt, self.transport_rtt) {
            (Some(echo), Some(transport)) => Some(Duration::from_secs_f64(echo.min(transport))),
            (echo, transport) => echo.or(transport).map(Duration::from_secs_f64),
        }
    }

    fn owd_ticks(&self) -> f64 {
        let rtt = self.rtt().map_or(0.0, |rtt| rtt.as_secs_f64());
        let baseline = if self.delivery.stream {
            self.delivery.min_rtt(rtt)
        } else {
            rtt
        };
        baseline * TICK_HZ * 0.5
    }

    pub(crate) fn transport(&mut self, kind: TransportKind, rtt: Option<Duration>) {
        self.delivery.stream = kind == TransportKind::WebSocket;
        self.transport_rtt(rtt);
    }

    pub(crate) fn observe_frame_interval(&mut self, dt: Duration) {
        let seconds = dt.as_secs_f64();
        let ticks = seconds * TICK_HZ;
        // Budget one slow frame of lead so the normal reserve remains
        // available for network variation between sends.
        let extra = if ticks >= 1.5 {
            ticks.min(MAX_FRAME_LEAD_TICKS)
        } else {
            0.0
        };
        // Keep some slack through short frames and bound the effect of a stall.
        self.frame_lead = extra.max(self.frame_lead - seconds);
    }

    pub(crate) fn slow_frames(&self) -> bool {
        self.frame_lead > 0.0
    }

    pub fn transport_rtt(&mut self, rtt: Option<Duration>) {
        self.transport_rtt = rtt.map(|rtt| rtt.as_secs_f64());
    }

    pub fn echo_rtt(&mut self, rtt: Duration) {
        let rtt = rtt.as_secs_f64();
        if let Some(last) = self.previous_rtt {
            self.jitter += ((rtt - last).abs() - self.jitter) * 0.125;
        }
        self.previous_rtt = Some(rtt);
        let smoothed = self.echo_rtt.get_or_insert(rtt);
        *smoothed += (rtt - *smoothed) * 0.125;
    }

    pub(crate) fn observe_input_arrival(
        &mut self,
        now: Duration,
        sent: Duration,
        tick: Tick,
        held_ms: u8,
    ) {
        // The echo names the server tick at which this input could first be used.
        let held_ticks = (f64::from(held_ms) * TICK_HZ / 1000.0).round();
        let uplink_phase = f64::from(tick) - 1.0 - held_ticks - sent.as_secs_f64() * TICK_HZ;
        let rtt = now
            .saturating_sub(sent)
            .saturating_sub(Duration::from_millis(held_ms.into()));
        self.delivery.echo(now, uplink_phase, rtt);
        self.echo_rtt(rtt);
    }

    pub fn start(&mut self, now: Duration, tick: Tick) {
        self.last = Some(now);
        self.observe(now, tick);
        self.awaiting_rtt = self.rtt().is_none();
        self.reserve = (2.0 + self.jitter * TICK_HZ).clamp(1.0, 12.0);
        self.anchor(f64::from(tick) + self.owd_ticks());
    }

    pub fn observe(&mut self, now: Duration, tick: Tick) {
        if let Some(last) = self.last_tick
            && tick > last
        {
            self.gaps[self.gap_index] = tick - last;
            self.gap_index = (self.gap_index + 1) % INTERVAL_GAPS;
        }
        self.last_tick = self.last_tick.max(Some(tick));
        self.delivery.snapshot(now);
        self.samples[self.sample_index] =
            Some((now, now.as_secs_f64() * TICK_HZ - f64::from(tick)));
        self.sample_index = (self.sample_index + 1) % SAMPLE_CAPACITY;
    }

    pub fn feedback(&mut self, now: Duration, margin: i8, substituted: u8) {
        self.record_feedback(margin);
        if substituted != 0 {
            self.high_margin = None;
            if !self.recovering
                && self
                    .last_increase
                    .is_none_or(|last| now.saturating_sub(last) >= Duration::from_millis(100))
            {
                self.reserve = (self.reserve + 1.0).min(12.0);
                self.last_increase = Some(now);
            }
            // Delay and loss bursts may cover several snapshots. Wait for the
            // buffer to recover before treating another miss as a new event.
            self.recovering = true;
            return;
        }
        if margin >= 1 {
            self.recovering = false;
        }
        if margin >= 3 {
            let since = self.high_margin.get_or_insert(now);
            if now.saturating_sub(*since) >= Duration::from_secs(1) {
                self.reserve = (self.reserve - 0.25).max(1.0);
                *since = now;
            }
        } else {
            self.high_margin = None;
        }
    }

    pub(crate) fn feedback_at(&mut self, now: Duration, tick: Tick, margin: i8, substituted: u8) {
        if !self.delivery.stream {
            self.feedback(now, margin, substituted);
            return;
        }
        let elapsed = self
            .last_feedback_tick
            .replace(tick)
            .map_or(0, |last| tick.saturating_sub(last));
        self.record_feedback(margin);
        // Misses during a stall describe the outage that just ended. Use
        // ordinary deliveries to steer the standing reserve and let the
        // delivery window account for transient increases separately.
        if self.delivery.stall < 1.0 && (substituted == 0 || margin >= -1) {
            let error = 1.43 - f64::from(margin.clamp(-1, 8));
            self.reserve =
                (self.reserve + error * f64::from(elapsed.min(4)) / TICK_HZ).clamp(1.0, 12.0);
        }
    }

    fn record_feedback(&mut self, margin: i8) {
        self.counters.margin[usize::from((i16::from(margin) + 32).clamp(0, 63) as u8)] += 1;
        self.counters.reserve_sum += self.reserve;
        self.counters.reserve_samples += 1;
    }

    /// Returns true when all three clocks are reanchored.
    pub fn advance(&mut self, now: Duration, newest_snapshot: Option<Tick>) -> bool {
        let Some(last) = self.last else { return false };
        if now < last {
            return false;
        }
        let dt = now.saturating_sub(last).as_secs_f64();
        self.last = Some(now);
        let (mut min, mut max) = (f64::INFINITY, f64::NEG_INFINITY);
        for (arrival, sample) in self.samples.iter().flatten() {
            if now.saturating_sub(*arrival) <= CLOCK_WINDOW {
                min = min.min(*sample);
                max = max.max(*sample);
            }
        }
        let spread = if min.is_finite() { max - min } else { 0.0 };
        if self.delivery.stream {
            self.delivery.advance(now, dt, spread);
        }
        let step = dt * TICK_HZ;
        let owd = self.owd_ticks();
        let mut server_step = step;
        let mut newest_estimate = None;
        if min.is_finite() {
            let delay = (self.min_delay() + spread + (spread * 0.5).min(2.0)).min(30.0);
            let shrink = if self.delay - delay > 4.0 { 1.0 } else { 0.25 };
            self.delay = (self.delay - dt * shrink).max(delay);
            let desired = now.as_secs_f64() * TICK_HZ - min + owd;
            if self.awaiting_rtt && self.rtt().is_some() {
                self.awaiting_rtt = false;
                self.anchor(desired);
                return true;
            }
            let error = desired - (self.server + step);
            if error.abs() > 15.0 {
                self.counters.resyncs += 1;
                self.anchor(desired);
                return true;
            }
            server_step *= 1.0 + (0.1 * error).clamp(-0.02, 0.02);
            newest_estimate = Some(desired);
        }
        self.server += server_step;
        let target = self.input_base(now, owd) + self.reserve;
        let target = if self.delivery.stream {
            // Limit the stall allowance while preserving the ordinary path lead.
            let headroom = (self.server + STREAM_LEAD_CAP_TICKS - target).max(0.0);
            target + self.delivery.stall.min(headroom)
        } else {
            target
        } + self.frame_lead;
        let input_error = target - (self.input + server_step);
        self.input += server_step * (1.0 + (input_error * 0.1).clamp(-0.02, 0.02));
        if input_error > 2.0 && dt > 0.0 {
            self.input += 1.0;
        }

        let braking = newest_snapshot.is_some_and(|tick| f64::from(tick) - self.render < 2.0);
        let render_error = self.server - owd - self.delay - (self.render + step);
        let pace = if braking {
            0.90
        } else {
            1.0 + (render_error * 0.1).clamp(-0.04, 0.04)
        };
        self.render += step * pace;
        if let Some(tick) = newest_snapshot {
            self.pass(tick, newest_estimate, owd);
        }
        false
    }

    /// Keeps the prediction target past the newest snapshot. The server stepped
    /// that tick before sending it, so a target at or behind it proves the
    /// estimate stale: this clock lost time against the server (a hitch, a
    /// suspended tab, fixed steps under load) by less than the 15 ticks that
    /// reanchor it. Slewing 2 % would leave prediction with no tick to step,
    /// and so no input sampled or sent, for seconds.
    ///
    /// The server and input clocks jump forward to the windowed estimate they
    /// were slewing toward, and never back, so a late or reordered snapshot
    /// cannot trigger this: only one from past the target can. The render
    /// clock keeps slewing, which moves remote units smoothly.
    fn pass(&mut self, newest: Tick, estimate: Option<f64>, owd: f64) {
        if newest < self.prediction_target() {
            return;
        }
        let server = estimate
            .unwrap_or(self.server)
            .max(self.server)
            .max(f64::from(newest));
        // Echo phases recorded before the slip are early by as much.
        self.delivery.shift(server - self.server);
        self.server = server;
        self.input = self
            .input
            .max(server + owd + self.reserve + self.frame_lead);
        self.counters.resyncs += 1;
    }

    fn input_base(&self, now: Duration, owd: f64) -> f64 {
        let nominal = self.server + owd;
        if self.transport_rtt.is_none() && !self.delivery.stream {
            return nominal;
        }
        // Fast downlink samples can put the clock ahead on a variable link.
        // An independent uplink estimate bounds the phase against that bias.
        self.delivery.phase(now, CLOCK_WINDOW, nominal)
    }

    /// High-quantile deadline estimate for a new input sent this frame.
    pub fn input_arrival_tick(&self) -> Tick {
        let owd = self.owd_ticks();
        let estimated = if self.delivery.stream {
            let now = self.last.unwrap_or_default();
            self.input_base(now, owd) + self.delivery.deadline_padding()
        } else {
            self.server + owd
        };
        estimated.floor().max(0.0) as Tick
    }

    pub fn prediction_target(&self) -> Tick {
        // Step through the input clock's current tick. The predictor's world
        // tick and this target both denote the next tick after those inputs.
        (self.input.floor().max(0.0) as Tick).saturating_add(1)
    }

    pub(crate) fn first_input_tick(&self) -> Tick {
        // At join, fill the extra lead with real inputs starting at the
        // ordinary path deadline.
        (self.input - self.frame_lead).floor().max(0.0) as Tick
    }

    fn anchor(&mut self, server: f64) {
        let owd = self.owd_ticks();
        self.server = server;
        self.input = server + owd + self.reserve + self.frame_lead;
        self.render = server - owd - self.delay;
    }
}

impl Default for ClockCounters {
    fn default() -> Self {
        Self {
            resyncs: 0,
            reserve_sum: 0.0,
            reserve_samples: 0,
            margin: [0; 64],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_fraction_stays_in_the_current_tick_when_rounded() {
        let mut clock = Clock::default();
        clock.transport_rtt(Some(Duration::from_nanos(33_333_333)));
        clock.start(Duration::ZERO, 100);

        // The round trip is just under two ticks, placing the input
        // clock just before tick 104 after adding the two-tick reserve.
        assert_eq!(clock.prediction_target(), 104);
        assert_eq!(clock.input_fraction(), 1.0_f32.next_down());

        clock.advance(Duration::from_nanos(1), None);
        assert_eq!(clock.prediction_target(), 105);
        assert!((0.0..1e-6).contains(&clock.input_fraction()));
    }

    #[test]
    fn a_snapshot_past_the_target_jumps_server_and_input_forward_only() {
        let time = |tick: Tick| Duration::from_nanos(u64::from(tick) * 1_000_000_000 / 60);
        let mut clock = Clock::default();
        clock.transport_rtt(Some(Duration::from_millis(20)));
        clock.start(time(0), 0);
        for frame in 1..120 {
            clock.observe(time(frame), frame);
            assert!(!clock.advance(time(frame), Some(frame)));
        }
        assert_eq!(clock.counters().resyncs, 0);
        let lead = clock.input() - clock.server();

        // Snapshots older than the newest, or late by any amount, change nothing.
        let (server, input) = (clock.server(), clock.input());
        clock.observe(time(120), 100);
        clock.advance(time(120), Some(120));
        assert_eq!(clock.counters().resyncs, 0);
        assert!((clock.server() - server - 1.0).abs() < 0.03);
        assert!((clock.input() - input - 1.0).abs() < 0.03);

        // The server runs 10 ticks on while this clock stands still.
        let (server, render) = (clock.server(), clock.render());
        clock.observe(time(121), 131);
        clock.advance(time(121), Some(131));
        assert_eq!(clock.counters().resyncs, 1);
        assert!(
            (clock.server() - server - 11.0).abs() < 0.1,
            "{}",
            clock.server()
        );
        assert!((clock.input() - clock.server() - lead).abs() < 0.1);
        assert!(clock.prediction_target() > 131);
        // The render clock slews, so remote units do not jump.
        assert!(clock.render() - render < 1.05);

        // In step again, the clock stays where it jumped to.
        for frame in 122..600 {
            let (server, input) = (clock.server(), clock.input());
            clock.observe(time(frame), frame + 10);
            clock.advance(time(frame), Some(frame + 10));
            assert!((clock.server() - server - 1.0).abs() < 0.03);
            assert!((clock.input() - input - 1.0).abs() < 0.03);
        }
        assert_eq!(clock.counters().resyncs, 1);
        assert!((clock.server() - 609.0 - (clock.rtt().unwrap().as_secs_f64() * 30.0)).abs() < 0.2);
    }

    #[test]
    fn stream_lead_slews_up_during_a_stall_and_returns_on_a_quiet_link() {
        let time = |tick: Tick| Duration::from_nanos(u64::from(tick) * 1_000_000_000 / 60);
        let mut clock = Clock::default();
        clock.transport(TransportKind::WebSocket, None);
        clock.echo_rtt(Duration::from_millis(100));
        clock.start(time(3), 0);
        let steady_lead = clock.input() - clock.server();
        let mut peak = steady_lead;
        for frame in 4..2400 {
            let now = time(frame);
            if frame == 108 {
                for tick in 87..=105 {
                    clock.observe(now, tick);
                }
                clock.observe_input_arrival(now, time(83), 105, 0);
            } else if !(90..108).contains(&frame) {
                clock.observe(now, frame - 3);
                if frame.is_multiple_of(15) {
                    clock.observe_input_arrival(now, time(frame - 6), frame - 3, 0);
                }
            }
            let server = clock.server();
            let input = clock.input();
            assert!(!clock.advance(now, None));
            let server_step = clock.server() - server;
            let input_step = clock.input() - input;
            assert!(input_step >= server_step * 0.98 - 1e-9);
            assert!(input_step <= server_step * 1.02 + 1.0 + 1e-9);
            peak = peak.max(clock.input() - clock.server());
        }
        assert!(peak > steady_lead + 8.0);
        assert!(peak <= STREAM_LEAD_CAP_TICKS + 0.01);
        assert!((clock.input() - clock.server() - steady_lead).abs() < 2.0);
    }
}
