//! Track discovery (ADR 20261025-54): seeds from the collection, the event-log
//! state every device folds, the Listen queue, crates and how their tracks are found.

pub mod api;
pub mod crate_resolver;
pub mod crates;
pub mod genres;
pub mod names;
pub mod queue;
pub mod release_match;
pub mod seed_finder;
pub mod starter;
pub mod state;
