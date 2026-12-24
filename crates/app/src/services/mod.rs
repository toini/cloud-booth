//! The .NET client's `Services/`.

pub mod app_data;
pub mod audio;
pub mod auth;
pub mod cache;
#[cfg(target_arch = "wasm32")]
pub mod cast;
#[cfg(not(target_arch = "wasm32"))]
#[path = "cast_native.rs"]
pub mod cast;
pub mod collection;
pub mod crates;
pub mod discover;
pub mod discover_api;
pub mod discover_features;
pub mod discover_store;
pub mod drive;
pub mod drive_audio;
pub mod errors;
pub mod layout;
/// Android has its own, from the Media3 service.
#[cfg(target_arch = "wasm32")]
pub mod media_session;
pub mod memory;
pub mod player;
pub mod remote;
pub mod remote_bridge;
#[cfg(not(target_arch = "wasm32"))]
pub mod sampled_peaks;
pub mod search;
pub mod spotify;
