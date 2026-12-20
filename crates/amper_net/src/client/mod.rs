//! Transport-independent client replication and virtual-time presentation clocks.

mod progress;
pub use crate::flow::Failure;
pub use progress::{JoinAssets, JoinProgress, JoinTask};

pub mod clock;
mod confirm;
mod delivery;
pub mod input;
pub mod interpolation;
mod join;
mod session;
mod timing;
pub use timing::{JoinReport, JoinTiming};

pub use confirm::{Mispredicted, PREDICTION_CAPACITY};
pub use join::{Join, JoinError, JoinState};
pub use session::{
    ClientCounters, ClientSession, Due, EventSource, GameSample, LINK_LOST, LINK_STALLED,
    LinkHealth, LinkState, Remote,
};

/// The control kinds a join handshake uses, shared with the server helper.
pub use crate::transport::JoinProtocol;
