use super::clock::TICK_HZ;
use std::time::Duration;

const ECHO_SAMPLES: usize = 32;
const QUIET_ECHO_SAMPLES: usize = 8;
const DELIVERY_WINDOW: Duration = Duration::from_secs(8);
const MAX_STALL_TICKS: f64 = 24.0;
const QUIET_SPREAD_TICKS: f64 = 1.75;

#[derive(Clone, Copy)]
struct Echo {
    received: Duration,
    phase: f64,
    rtt: f64,
}

#[derive(Default)]
pub(super) struct Delivery {
    pub stream: bool,
    pub stall: f64,
    echoes: [Option<Echo>; ECHO_SAMPLES],
    next_echo: usize,
    refresh_at: Duration,
    phase: Option<f64>,
    tail: f64,
    min_rtt: Option<f64>,
    last_snapshot: Option<Duration>,
}

impl Delivery {
    pub fn snapshot(&mut self, now: Duration) {
        self.last_snapshot = Some(now);
    }

    pub fn echo(&mut self, now: Duration, phase: f64, rtt: Duration) {
        self.echoes[self.next_echo] = Some(Echo {
            received: now,
            phase,
            rtt: rtt.as_secs_f64(),
        });
        self.next_echo = (self.next_echo + 1) % ECHO_SAMPLES;
        self.refresh_at = now;
    }

    /// Moves the recorded uplink phases later by `ticks`, after the caller's
    /// clock jumped that far forward against the time base they were taken in.
    pub fn shift(&mut self, ticks: f64) {
        for echo in self.echoes.iter_mut().flatten() {
            echo.phase += ticks;
        }
        if let Some(phase) = &mut self.phase {
            *phase += ticks;
        }
    }

    pub fn min_rtt(&self, rtt: f64) -> f64 {
        self.min_rtt.map_or(rtt, |sample| sample.min(rtt))
    }

    pub fn phase(&self, now: Duration, window: Duration, nominal: f64) -> f64 {
        let tick = now.as_secs_f64() * TICK_HZ;
        if self.stream {
            return self.phase.map_or(nominal, |phase| tick + phase);
        }
        let mut fastest = f64::INFINITY;
        let mut count = 0;
        for index in 1..=QUIET_ECHO_SAMPLES {
            let Some(echo) = self.echoes[(self.next_echo + ECHO_SAMPLES - index) % ECHO_SAMPLES]
            else {
                break;
            };
            if now.saturating_sub(echo.received) <= window {
                fastest = fastest.min(echo.phase);
                count += 1;
            }
        }
        if count < 2 {
            nominal
        } else {
            nominal.min(tick + fastest)
        }
    }

    pub fn advance(&mut self, now: Duration, dt: f64, spread: f64) {
        if now >= self.refresh_at {
            self.refresh(now);
        }
        // Snapshot silence signals a stall before any echo arrives. The burst
        // of snapshots on recovery measures how long the queue held them.
        let silence = self.last_snapshot.map_or(0.0, |arrival| {
            now.saturating_sub(arrival).as_secs_f64() * TICK_HZ
        });
        let burst = if spread > QUIET_SPREAD_TICKS {
            spread
        } else {
            0.0
        };
        let target = self.tail.max(burst).max(silence - 5.0);
        self.stall += (target.min(MAX_STALL_TICKS) - self.stall).clamp(-dt, dt * TICK_HZ * 0.5);
    }

    pub fn deadline_padding(&self) -> f64 {
        self.tail.max(self.stall)
    }

    fn refresh(&mut self, now: Duration) {
        let mut phases = [0.0; ECHO_SAMPLES];
        let mut count = 0;
        let mut min_rtt = f64::INFINITY;
        self.refresh_at = Duration::MAX;
        for echo in self.echoes.iter().flatten() {
            let expires = echo.received.saturating_add(DELIVERY_WINDOW);
            if now < expires {
                phases[count] = echo.phase;
                count += 1;
                min_rtt = min_rtt.min(echo.rtt);
                self.refresh_at = self.refresh_at.min(expires);
            }
        }
        self.min_rtt = min_rtt.is_finite().then_some(min_rtt);
        if count < 2 {
            self.phase = None;
            self.tail = 0.0;
            return;
        }
        phases[..count].sort_unstable_by(f64::total_cmp);
        let baseline = phases[count.div_ceil(4) - 1];
        self.phase = Some(baseline);
        self.tail = (phases[(count * 95).div_ceil(100) - 1] - baseline).min(MAX_STALL_TICKS);
    }
}
