//! The .NET client's `Components/`.

pub mod audio_track;
pub mod column_picker;
pub mod discover;
pub mod error_banner;
pub mod folder_tree;
pub mod mixer;
pub mod player_bar;
pub mod search_link;
pub mod seeds_tab;
pub mod set_detail;
pub mod shell;
pub mod spotify_nav;
#[cfg(target_arch = "wasm32")]
pub mod waveform;
#[cfg(not(target_arch = "wasm32"))]
#[path = "waveform_native.rs"]
pub mod waveform;
