//! The DJ playback engine (ADR 20261220-83): sample-exact gapless playback, crossfades, a 3-band EQ, tempo change with
//! key lock, and beat-matched transitions from Traktor's beatgrids and cue points.
//!
//! PCM in, PCM out. The crate does no network or file I/O and keeps no clocks of its own: a host (the web worker and
//! audio worklet, or the Android media service) decodes with [`decode::Decoder`] from a source it provides, pushes the
//! frames into an [`engine::Engine`] and pulls the mixed output from it. That is what lets one engine build for wasm32,
//! native and 32-bit and 64-bit Android.
//!
//! All audio is stereo, interleaved `f32` frames (`[l0, r0, l1, r1, …]`).

// Tests may unwrap (CLAUDE.md: no unwrap outside tests and startup config).
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod beatgrid;
pub mod deck;
pub mod decode;
pub mod engine;
pub mod eq;
mod mp3;
pub mod resample;
pub mod stretch;
pub mod transition;

/// Every buffer in the engine is stereo.
pub const CHANNELS: usize = 2;

pub use beatgrid::Beatgrid;
pub use engine::{Engine, EngineError, Event, TrackId};
pub use transition::{TrackPlan, Transition, TransitionKind, TransitionOptions};
