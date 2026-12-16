//! Decides whether a canvas readback shows a presented surface.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PresentStatus {
    Presenting,
    NotPresenting,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PresentOutcome {
    Decided(PresentStatus),
    Unchecked,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PresentResult {
    pub(crate) generation: u64,
    pub(crate) outcome: PresentOutcome,
}

impl PresentResult {
    pub(crate) fn new(generation: u64, outcome: PresentOutcome) -> Self {
        Self {
            generation,
            outcome,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckState {
    Waiting(u32),
    InFlight,
    Done,
}

/// Tracks the frame countdown and surface generation for one present check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PresentCheck {
    generation: u64,
    state: CheckState,
}

impl Default for PresentCheck {
    fn default() -> Self {
        Self {
            generation: 0,
            state: CheckState::Waiting(3),
        }
    }
}

impl PresentCheck {
    /// Advances one presented frame and returns whether the readback should start.
    pub(crate) fn presented(&mut self) -> bool {
        match self.state {
            CheckState::Waiting(1) => {
                self.state = CheckState::InFlight;
                true
            }
            CheckState::Waiting(remaining) => {
                self.state = CheckState::Waiting(remaining - 1);
                false
            }
            CheckState::InFlight | CheckState::Done => false,
        }
    }

    /// Restarts an unfinished check for a new surface configuration.
    pub(crate) fn reconfigure(&mut self) -> bool {
        match self.state {
            CheckState::Done => false,
            CheckState::Waiting(_) | CheckState::InFlight => {
                self.generation = self.generation.wrapping_add(1);
                self.state = CheckState::Waiting(3);
                true
            }
        }
    }

    /// Restarts the check after the surface itself is recreated.
    pub(crate) fn recreate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.state = CheckState::Waiting(3);
    }

    /// Returns the generation that a new readback result must carry.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Accepts one in-flight result from the current generation and finishes the check.
    pub(crate) fn accept(&mut self, result: &PresentResult) -> bool {
        if self.state != CheckState::InFlight || result.generation != self.generation {
            return false;
        }
        self.state = CheckState::Done;
        true
    }
}

/// Returns `NotPresenting` when every pixel is fully transparent, otherwise `Presenting`.
pub(crate) fn present_status(rgba: &[u8]) -> PresentStatus {
    if rgba.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 0) {
        PresentStatus::NotPresenting
    } else {
        PresentStatus::Presenting
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn present_status_reads_alpha() {
        assert_eq!(
            present_status(&[0, 0, 0, 0, 0, 0, 0, 0]),
            PresentStatus::NotPresenting
        );
        assert_eq!(
            present_status(&[38, 48, 61, 255, 38, 48, 61, 255]),
            PresentStatus::Presenting
        );
        assert_eq!(
            present_status(&[0, 0, 0, 0, 38, 48, 61, 255]),
            PresentStatus::Presenting
        );
        assert_eq!(present_status(&[]), PresentStatus::NotPresenting);
    }

    #[test]
    fn stale_completion_does_not_finish_the_replacement_check() {
        let mut check = PresentCheck::default();
        assert!(!check.presented());
        assert!(!check.presented());
        assert!(check.presented());
        let stale = PresentResult::new(
            check.generation(),
            PresentOutcome::Decided(PresentStatus::NotPresenting),
        );

        assert!(check.reconfigure());
        assert!(!check.presented());
        assert!(!check.presented());
        assert!(check.presented());
        assert!(!check.accept(&stale));

        let fresh = PresentResult::new(
            check.generation(),
            PresentOutcome::Decided(PresentStatus::Presenting),
        );
        assert!(check.accept(&fresh));
        assert!(!check.reconfigure());
    }

    #[test]
    fn reconfigure_restarts_the_countdown() {
        let mut check = PresentCheck::default();
        assert!(!check.presented());
        assert!(!check.presented());
        assert!(check.reconfigure());
        assert!(!check.presented());
        assert!(!check.presented());
        assert!(check.presented());
    }

    #[test]
    fn recreate_restarts_a_finished_check() {
        let mut check = PresentCheck::default();
        assert!(!check.presented());
        assert!(!check.presented());
        assert!(check.presented());
        let first = PresentResult::new(check.generation(), PresentOutcome::Unchecked);
        assert!(check.accept(&first));
        let old = PresentResult::new(
            check.generation(),
            PresentOutcome::Decided(PresentStatus::NotPresenting),
        );

        check.recreate();
        assert!(!check.accept(&old));
        assert!(!check.presented());
        assert!(!check.presented());
        assert!(check.presented());
        assert!(!check.accept(&old));
        let fresh = PresentResult::new(check.generation(), PresentOutcome::Failed("x".into()));
        assert!(check.accept(&fresh));
        assert!(!check.reconfigure());
    }
}
