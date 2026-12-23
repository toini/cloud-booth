//! Pure domain logic shared by the server, the Dioxus app and the Android media service (ADR 20261220-17).
//! No I/O: callers hand in bytes and strings.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod discover;
pub mod drive_query;
pub mod models;
pub mod nml;
pub mod peaks;
pub mod remote;
pub mod search;
pub mod set_matcher;
pub mod spotify;
pub mod time;

mod text;

#[cfg(test)]
mod test_util;
