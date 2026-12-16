//! Presentation for the match connection. The game owns retry policy and assets.
use super::{JoinError, LinkState};
use crate::{flow::Failure, transport::Close};
use amper_core::Seat;
use std::{fmt, time::Duration};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
/// Task to display during a join attempt.
pub enum JoinTask {
    /// Opening the transport.
    Transport,
    /// Checking client and server compatibility.
    Compatibility,
    /// Waiting for seat assignment.
    Welcome,
    /// Waiting for the next connection attempt.
    Retrying {
        /// Whole seconds until retry, rounded up by [JoinProgress::retrying].
        seconds: u64,
    },
    /// Waiting for the host to start.
    WaitingForHost,
    /// Waiting for the initial snapshot.
    FirstSnapshot,
    /// Loading the first-frame working set.
    Assets,
    /// Drawing the first match frame.
    FirstFrame,
}

impl fmt::Display for JoinTask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Transport => "Connecting",
            Self::Compatibility => "Checking compatibility",
            Self::Welcome => "Waiting for a seat",
            Self::Retrying { seconds } => return write!(f, "Retrying in {seconds} s"),
            Self::WaitingForHost => "Waiting for host",
            Self::FirstSnapshot => "Waiting for the first snapshot",
            Self::Assets => "Loading",
            Self::FirstFrame => "Drawing the first frame",
        })
    }
}

impl From<JoinError> for Failure {
    fn from(error: JoinError) -> Self {
        match error {
            JoinError::Timeout => Self::Timeout,
            JoinError::Closed(close) => Self::Closed(close),
            other => Self::Handshake(other),
        }
    }
}

/// Supply the first-frame working set, excluding optional background loads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JoinAssets {
    /// Required assets are still loading.
    Loading {
        /// Completed work in caller-defined units.
        done: u64,
        /// Expected work in the same units, or `None` when unknown.
        total: Option<u64>,
    },
    /// All required assets are available.
    Ready,
    /// A required asset failed to load.
    Failed,
}

/// Connecting and Loading correspond to the online flow's progress states.
/// A seat is the signal to build the session and send Ready.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum JoinProgress {
    /// Connection task before seat assignment.
    Connecting(JoinTask),
    /// Assigned seat for session creation.
    Seat(Seat),
    /// Work remaining before play.
    Loading {
        /// Current operation.
        task: JoinTask,
        /// Completed work in caller-defined units.
        done: u64,
        /// Expected work in the same units, or `None` when unknown.
        total: Option<u64>,
    },
    /// The first match frame has been drawn on a live link.
    InMatch,
    /// Join failure for display and recovery.
    Error(Failure),
}

impl JoinProgress {
    /// Show the caller's backoff, rounding up until the next dial is due.
    pub fn retrying(remaining: Duration) -> Self {
        if remaining.is_zero() {
            return Self::Connecting(JoinTask::Transport);
        }
        let seconds = remaining
            .as_secs()
            .saturating_add(u64::from(remaining.subsec_nanos() != 0));
        Self::Connecting(JoinTask::Retrying { seconds })
    }

    pub(super) fn deadline(self, remaining: Duration) -> Self {
        if remaining.is_zero() && matches!(self, Self::Connecting(_) | Self::Loading { .. }) {
            Self::Error(Failure::Timeout)
        } else {
            self
        }
    }

    pub(super) fn session(
        link: LinkState,
        closed: Option<Close>,
        waiting: bool,
        assets: JoinAssets,
        drawn: bool,
    ) -> Self {
        if let Some(close) = closed {
            return Self::Error(Failure::Closed(close));
        }
        if !waiting && link == LinkState::Lost {
            return Self::Error(Failure::Closed(Close::CONNECTION_LOST));
        }
        let task = match assets {
            JoinAssets::Failed => return Self::Error(Failure::Assets),
            JoinAssets::Loading { done, total } => {
                return Self::Loading {
                    task: JoinTask::Assets,
                    done,
                    total,
                };
            }
            JoinAssets::Ready if waiting => JoinTask::WaitingForHost,
            JoinAssets::Ready if link == LinkState::Joining => JoinTask::FirstSnapshot,
            JoinAssets::Ready if !drawn => JoinTask::FirstFrame,
            JoinAssets::Ready => return Self::InMatch,
        };
        Self::Loading {
            task,
            done: 0,
            total: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdown_rounds_up_and_stops() {
        assert_eq!(
            JoinProgress::retrying(Duration::from_millis(1001)),
            JoinProgress::Connecting(JoinTask::Retrying { seconds: 2 })
        );
        assert_eq!(
            JoinProgress::retrying(Duration::ZERO),
            JoinProgress::Connecting(JoinTask::Transport)
        );
    }

    #[test]
    fn each_gate_has_a_state_and_errors_win() {
        use JoinAssets::*;
        use JoinProgress::{Error, InMatch};
        use LinkState::{Joining, Live};
        let state = |link, waiting, assets, drawn| {
            JoinProgress::session(link, None, waiting, assets, drawn)
        };
        let loading = |task| JoinProgress::Loading {
            task,
            done: 0,
            total: None,
        };
        assert_eq!(
            state(Joining, true, Ready, false),
            loading(JoinTask::WaitingForHost)
        );
        assert_eq!(
            state(Joining, false, Ready, false),
            loading(JoinTask::FirstSnapshot)
        );
        assert_eq!(
            state(Live, false, Ready, false),
            loading(JoinTask::FirstFrame)
        );
        assert_eq!(state(Live, false, Ready, true), InMatch);
        assert_eq!(state(Joining, true, Failed, false), Error(Failure::Assets));
        assert_eq!(
            state(
                Live,
                false,
                Loading {
                    done: 2,
                    total: Some(3)
                },
                false
            ),
            JoinProgress::Loading {
                task: JoinTask::Assets,
                done: 2,
                total: Some(3)
            }
        );
        let close = Close::from_code(8);
        assert_eq!(
            JoinProgress::session(Joining, Some(close), true, Ready, false),
            Error(Failure::Closed(close))
        );
    }
}
