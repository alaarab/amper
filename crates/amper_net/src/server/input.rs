//! Per-seat command inbox and input substitution.

use crate::{
    client::input::{PRESS_WINDOW, REQUEST_WINDOW},
    header::SUBSTITUTION_TICKS,
    replicate::{InputAcks, PressDisposition, SequencedInput},
};
use amper_core::Tick;
use arrayvec::ArrayVec;

const INPUTS: usize = 64;
const MAX_AHEAD: Tick = 60;
const REPEAT_TICKS: u8 = 6;

pub struct InputBuffer<I, P, Q> {
    received: [Option<(Tick, I)>; INPUTS],
    newest: Option<Tick>,
    last: Option<I>,
    missing: u8,
    substituted: u8,
    margin: i8,
    presses: Stream<P, PRESS_WINDOW>,
    requests: Stream<Q, REQUEST_WINDOW>,
}

impl<I: Copy, P: Copy, Q: Copy> Default for InputBuffer<I, P, Q> {
    fn default() -> Self {
        Self {
            received: [None; INPUTS],
            newest: None,
            last: None,
            missing: 0,
            substituted: 0,
            margin: 31,
            presses: Stream::default(),
            requests: Stream::default(),
        }
    }
}

pub struct Stepped<I, P, Q> {
    pub held: Option<I>,
    pub press: Option<SequencedInput<P>>,
    pub requests: ArrayVec<SequencedInput<Q>, REQUEST_WINDOW>,
    pub rejected: ArrayVec<(SequencedInput<P>, PressDisposition), PRESS_WINDOW>,
    pub substituted: bool,
    pub margin: i8,
}

impl<I: Copy, P: Copy, Q: Copy> InputBuffer<I, P, Q> {
    pub fn receive(
        &mut self,
        now: Tick,
        newest: Tick,
        held: &[I],
        presses: &[SequencedInput<P>],
        requests: &[SequencedInput<Q>],
    ) {
        for (index, &input) in held.iter().enumerate() {
            let Some(tick) = newest.checked_sub(index as Tick) else {
                break;
            };
            if tick >= now && tick - now < MAX_AHEAD {
                let slot = &mut self.received[tick as usize % INPUTS];
                if slot.is_none_or(|(stored, _)| stored != tick) {
                    *slot = Some((tick, input));
                }
                self.newest = Some(self.newest.map_or(tick, |old| old.max(tick)));
            }
        }
        self.presses.receive(now, presses);
        self.requests.receive(now, requests);
    }

    pub fn step(&mut self, tick: Tick, neutral: impl FnOnce(I) -> I) -> Stepped<I, P, Q> {
        self.step_with_request_kinds(tick, neutral, |_| None)
    }

    pub fn step_with_request_kinds(
        &mut self,
        tick: Tick,
        neutral: impl FnOnce(I) -> I,
        request_kind: impl Fn(Q) -> Option<u8>,
    ) -> Stepped<I, P, Q> {
        let received = self.received[tick as usize % INPUTS]
            .take()
            .filter(|(stored, _)| *stored == tick);
        let substituted = received.is_none();
        let held = if let Some((_, held)) = received {
            self.last = Some(held);
            self.missing = 0;
            Some(held)
        } else if let Some(last) = self.last {
            self.missing = self.missing.saturating_add(1);
            Some(if self.missing <= REPEAT_TICKS {
                last
            } else {
                neutral(last)
            })
        } else {
            None
        };
        let margin = self.record_step(tick, substituted);

        let mut press = None;
        let mut rejected = ArrayVec::new();
        while let Some(command) = self.presses.take_due(tick) {
            if tick - command.tick > MAX_AHEAD {
                rejected.push((command, PressDisposition::Expired));
            } else if let Some(superseded) = press.replace(command) {
                rejected.push((superseded, PressDisposition::Superseded));
            }
        }
        let mut requests = ArrayVec::new();
        // The ack is cumulative. Leave a blocked request and all its
        // successors pending so the stream applies in sequence.
        let mut kinds = ArrayVec::<_, REQUEST_WINDOW>::new();
        while let Some(command) = self.requests.due(tick) {
            let kind = request_kind(command.value);
            if let Some(kind) = kind {
                if kinds.contains(&kind) {
                    break;
                }
                kinds.push(kind);
            }
            self.requests.pop();
            if kind.is_some() || tick - command.tick <= MAX_AHEAD {
                requests.push(command);
            }
        }
        Stepped {
            held,
            press,
            requests,
            rejected,
            substituted,
            margin,
        }
    }

    pub fn input_acks(&self) -> InputAcks {
        InputAcks {
            press: self.presses.ack,
            request: self.requests.ack,
        }
    }

    pub fn take_feedback(&mut self) -> (i8, u8) {
        let margin = std::mem::replace(&mut self.margin, 31);
        (margin, self.substituted)
    }

    /// A step a bot played for the seat. The last input ages as in any other step without one, so
    /// the seat doesn't take it up again when it is handed back.
    pub(super) fn skip_step(&mut self, tick: Tick) {
        self.missing = self.missing.saturating_add(1);
        self.record_step(tick, true);
    }

    fn record_step(&mut self, tick: Tick, substituted: bool) -> i8 {
        let margin = self.newest.map_or(-32, |newest| {
            (i64::from(newest) - i64::from(tick)).clamp(-32, 31) as i8
        });
        self.margin = self.margin.min(margin);
        self.substituted =
            ((self.substituted << 1) | u8::from(substituted)) & ((1 << SUBSTITUTION_TICKS) - 1);
        margin
    }

    pub(crate) fn release(&mut self) {
        self.received.fill(None);
        self.newest = None;
        self.missing = REPEAT_TICKS;
    }
}

struct Stream<T, const N: usize> {
    pending: [Option<SequencedInput<T>>; N],
    ack: u16,
}

impl<T: Copy, const N: usize> Default for Stream<T, N> {
    fn default() -> Self {
        Self {
            pending: [None; N],
            ack: u16::MAX,
        }
    }
}

impl<T: Copy, const N: usize> Stream<T, N> {
    fn receive(&mut self, now: Tick, commands: &[SequencedInput<T>]) {
        for &input in commands {
            let distance = usize::from(input.seq.wrapping_sub(self.ack));
            if (1..=N).contains(&distance) && input.tick < now.saturating_add(MAX_AHEAD) {
                self.pending[usize::from(input.seq) % N].get_or_insert(input);
            }
        }
    }

    fn take_due(&mut self, tick: Tick) -> Option<SequencedInput<T>> {
        let command = self.due(tick)?;
        self.pop();
        Some(command)
    }

    fn due(&self, tick: Tick) -> Option<SequencedInput<T>> {
        self.pending[usize::from(self.ack.wrapping_add(1)) % N]
            .filter(|command| command.tick <= tick)
    }

    fn pop(&mut self) {
        self.ack = self.ack.wrapping_add(1);
        self.pending[usize::from(self.ack) % N] = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_fallback_before_first_input_and_after_repeats() {
        let mut buffer = InputBuffer::<u8, (), ()>::default();
        let startup = buffer.step(0, |_| 0);
        assert_eq!((startup.held, startup.substituted), (None, true));

        buffer.receive(1, 2, &[5], &[], &[]);
        let pending = buffer.step(1, |_| 0);
        assert_eq!((pending.held, pending.substituted), (None, true));
        let primed = buffer.step(2, |_| 0);
        assert_eq!((primed.held, primed.substituted), (Some(5), false));
        assert_eq!(buffer.take_feedback().1, 0b110);

        for tick in 3..9 {
            let repeat = buffer.step(tick, |_| 0);
            assert_eq!((repeat.held, repeat.substituted), (Some(5), true));
        }
        let neutral = buffer.step(9, |_| 0);
        assert_eq!((neutral.held, neutral.substituted), (Some(0), true));
        assert_eq!(buffer.take_feedback().1, 0b1111);
    }
}
