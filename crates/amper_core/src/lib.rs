//! The deterministic rules kernel shared by the server, the native client and the browser build.
//!
//! `amper_core` defines the contracts a simulation implements and the primitives those
//! contracts rely on: a fixed tick, deterministic f32 math, seeded random streams, canonical
//! state hashing, the bit-level wire format, and local prediction with checkpoint reconcile.
//! It knows nothing about rendering, IO or the wall clock, so the same code runs natively and
//! on `wasm32` and produces the same bits on both.
//!
//! # Main types
//!
//! - [`Rules`]: the trait a game implements to be stepped, hashed and replayed.
//! - [`Predicted`]: a [`Rules`] world whose local seat the client can capture, restore and replay.
//! - [`predictor::Predictor`]: local prediction, checkpoint history and reconcile against the
//!   authority.
//! - [`Tick`] and [`Seat`]: the tick counter and a player seat index.
//! - [`replay::Recorder`], [`replay::Replay`] and [`replay::Player`]: deterministic replays
//!   that record every seat's input per tick and play back unpaced, checking state hashes.
//! - [`Rng`]: a seeded PCG32 stream for bots and content; it is never used inside a step.
//! - [`Hasher64`]: FNV-1a over 64-bit words, used for state and trace hashes.
//! - [`Vec2`]: the ground-plane vector whose arithmetic matches the rules contract.
//! - [`wire::Wire`] and [`wire::Delta`]: full-record and baseline-delta encodings.
//! - [`det`]: the only place transcendentals and .NET-compatible rounding are allowed.
//!
//! # Features
//!
//! This crate has no Cargo features.
//!
//! # Example
//!
//! ```
//! use amper_core::{Hasher64, Rules, Tick};
//! struct Counter {
//!     tick: Tick,
//!     value: u32,
//! }
//! impl Rules for Counter {
//!     type Config = ();
//!     type Input = u32;
//!     type Event = ();
//!     fn new(_: &(), _seed: u64) -> Self {
//!         Self { tick: 0, value: 0 }
//!     }
//!     fn step(&mut self, inputs: &[u32], _events: &mut Vec<()>) {
//!         self.value = self.value.wrapping_add(inputs[0]);
//!         self.tick += 1;
//!     }
//!     fn tick(&self) -> Tick {
//!         self.tick
//!     }
//!     fn hash(&self) -> u64 {
//!         let mut h = Hasher64::new();
//!         h.u64(u64::from(self.tick)).u64(u64::from(self.value));
//!         h.finish()
//!     }
//! }
//! let mut world = Counter::new(&(), 0);
//! world.step(&[7], &mut Vec::new());
//! assert_eq!(world.tick(), 1);
//! ```

pub mod ability;
pub mod det;
pub mod effects;
pub mod hash;
pub mod predictor;
pub mod replay;
pub mod rng;
pub mod rules;
pub mod vec2;
pub mod wire;

pub use det::f32_bits;
pub use hash::Hasher64;
pub use rng::Rng;
pub use rules::{Predicted, Rules, Seat, Tick};
pub use vec2::Vec2;
