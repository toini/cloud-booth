//! `CastService` on Android: there is none. The Google Cast Web Sender SDK does not run inside an Android
//! WebView (ADR 20261220-17), so the Cast button never shows ([`is_available`] is false) and every call is
//! a no-op. Casting from the phone goes through the system's own output switcher on the Media3 session.

use tgd_core::models::FileEntry;

use crate::services::player::PlaybackState;

#[must_use]
pub fn is_available() -> bool {
    false
}

#[must_use]
pub fn is_connected() -> bool {
    false
}

#[must_use]
pub fn device_name() -> Option<String> {
    None
}

#[must_use]
pub fn current_file_id() -> Option<String> {
    None
}

#[must_use]
pub fn current_title() -> Option<String> {
    None
}

#[must_use]
pub fn state() -> PlaybackState {
    PlaybackState::Idle
}

#[must_use]
pub fn current_time() -> f64 {
    0.0
}

#[must_use]
pub fn duration() -> f64 {
    0.0
}

pub fn ensure_initialized() {}

pub async fn connect() {}

pub fn disconnect() {}

pub async fn load(_file: &FileEntry, _token: &str, _start_time: f64) {}

pub async fn toggle(_file: &FileEntry, _token: &str) {}

pub fn play_or_pause() {}

pub fn stop() {}

pub fn seek(_seconds: f64) {}
