//! `PlaybackMemory`: brings the last track back after a reload, loaded in the
//! player bar and paused where it was. It only observes the player.
//!
//! Stored in localStorage under `playback:v1`. The token is never stored: the
//! proxy reads the current one from a cookie. `remember.js` keeps the position
//! current (every 5 s, and on pause, seek, ended and pagehide, where an async
//! round trip into the app cannot be relied on).

use std::cell::RefCell;

use serde::{Deserialize, Serialize};
use tgd_core::models::playable_item::is_discover_id;

use crate::browser;
use crate::services::{auth, drive, player, remote};

/// The TV's position never reaches the local element, so it is saved from here.
const CAST_SAVE_INTERVAL_MS: f64 = 5000.0;
/// How long the restore waits for the remote room's first roster.
const ROOM_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

const VERSION: i32 = 1;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub v: i32,
    #[serde(rename = "fileId")]
    pub file_id: String,
    pub title: Option<String>,
    /// Not in records from before 2026-12-24.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(rename = "isWav")]
    pub is_wav: bool,
    pub duration: f64,
    pub position: f64,
    #[serde(rename = "savedAt")]
    pub saved_at: i64,
}

#[derive(Default)]
struct State {
    remembered_id: Option<String>,
    /// The title last saved with it.
    remembered_title: Option<String>,
    restore_done: bool,
    last_cast_save: f64,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    crate::platform::check_ui_thread("memory");
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// The player's `Changed` event.
pub fn on_player_changed() {
    // Another device's playback is that device's to remember (ADR 20261018-63 §5.5).
    if player::is_remote() {
        return;
    }
    let id = player::current_file_id();

    // A Discover preview's stream URL expires; a reload brings back the last
    // collection track instead.
    if is_discover_id(id.as_deref()) {
        return;
    }

    let Some(id) = id else {
        // Stopped: nothing was playing, so a reload should bring nothing back.
        // A Cast session without media also reads as none, and must not wipe
        // the local track's record.
        if !player::is_casting() && with(|s| s.remembered_id.take()).is_some() {
            store::forget();
        }
        return;
    };

    if with(|s| s.remembered_id.as_deref() != Some(id.as_str())) {
        with(|s| s.remembered_id = Some(id.clone()));
        #[allow(clippy::cast_possible_truncation)]
        let snapshot = Snapshot {
            v: VERSION,
            file_id: id,
            title: player::current_title(),
            artist: player::current_artist(),
            is_wav: player::current_is_wav(),
            duration: player::duration(),
            position: 0.0,
            saved_at: browser::epoch_ms() as i64,
        };
        remember(&snapshot, false);
        return;
    }

    // Android's player is a service the page cannot watch, so its position is saved from here too.
    if player::is_casting() || cfg!(not(target_arch = "wasm32")) {
        let now = browser::epoch_ms();
        // Paused, there may be no later change to save the position at.
        let paused = player::state() == player::PlaybackState::Paused;
        // After Next outside the app the title comes a moment later than the file.
        let title = player::current_title();
        let due = with(|s| {
            let renamed = s.remembered_title != title;
            let due = paused || renamed || now - s.last_cast_save >= CAST_SAVE_INTERVAL_MS;
            if due {
                s.last_cast_save = now;
                s.remembered_title.clone_from(&title);
            }
            due
        });
        if due {
            store::save_progress(
                title,
                player::current_artist(),
                player::duration(),
                player::current_time(),
            );
        }
    }
}

fn remember(snapshot: &Snapshot, restored: bool) {
    let Ok(json) = serde_json::to_string(snapshot) else {
        return;
    };
    if let Err(e) = store::remember(&json, restored) {
        // Remembering is a convenience; it must never break playback.
        browser::log(&format!("[PlaybackMemory] {e}"));
    }
}

/// Cues the remembered track, once per app lifetime. Never plays: browsers
/// block autoplay without a gesture, and surprise audio is worse than none.
pub async fn restore() {
    if with(|s| s.restore_done) || player::current_file_id().is_some() {
        return;
    }

    let raw = match store::read() {
        Ok(v) => v,
        Err(e) => {
            with(|s| s.restore_done = true);
            browser::log(&format!(
                "[PlaybackMemory] storage unavailable, not restoring: {e}"
            ));
            return;
        }
    };
    let Some(snapshot) = parse(raw.as_deref()) else {
        with(|s| s.restore_done = true);
        store::forget();
        return;
    };

    // No token yet: on the way to the sign-in page. Keep the record and try
    // again when the player bar renders after sign-in.
    let Some(token) = auth::get_token().await else {
        return;
    };

    // One small metadata call, so a file deleted since the last session is
    // dropped quietly rather than surfacing as a playback error.
    match drive::get_metadata(&snapshot.file_id, &token).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            with(|s| s.restore_done = true);
            browser::log(&format!(
                "[PlaybackMemory] {} is gone from Drive; forgetting it",
                snapshot.file_id
            ));
            store::forget();
            return;
        }
        // Token rejected: the page's own load handles sign-in. Keep the record.
        Err(_) => return,
    }

    // While another device is playing, this tab is its remote: cueing this
    // browser's own last track would turn it into a second player instead.
    if remote::enabled()
        && remote::wait_for_room(ROOM_WAIT).await.is_some()
        && remote::remote_snapshot().is_some()
    {
        with(|s| s.restore_done = true);
        browser::log("[PlaybackMemory] another device is playing; not restoring");
        return;
    }

    with(|s| s.restore_done = true);
    if player::current_file_id().is_some() {
        return; // the user started something meanwhile
    }

    // Set before cueing, or the change event would re-remember it at 0:00.
    with(|s| s.remembered_id = Some(snapshot.file_id.clone()));
    remember(&snapshot, true);
    player::cue(
        &snapshot.file_id,
        snapshot.title.clone(),
        snapshot.artist.clone(),
        snapshot.is_wav,
        snapshot.duration,
        snapshot.position,
    )
    .await;
}

/// The record's storage: `remember.js` on the web, the same key in Rust on Android.
#[cfg(target_arch = "wasm32")]
mod store {
    use crate::browser;
    use crate::js;
    use crate::services::player;

    pub fn read() -> Result<Option<String>, String> {
        js::remember_read_playback()
            .map(|v| v.as_string())
            .map_err(|e| browser::js_error_text(&e))
    }

    pub fn forget() {
        let _ = js::remember_forget_playback();
    }

    pub fn remember(json: &str, restored: bool) -> Result<(), String> {
        let element = player::media_element();
        js::remember_playback(json, &element, restored).map_err(|e| browser::js_error_text(&e))
    }

    /// The TV's position. The page starts a track with its title and length, so the record has those.
    pub fn save_progress(
        _title: Option<String>,
        _artist: Option<String>,
        _duration: f64,
        seconds: f64,
    ) {
        let _ = js::remember_save_position(seconds);
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod store {
    use std::cell::RefCell;

    use super::{Snapshot, VERSION, parse};
    use crate::browser;

    const PLAYBACK_KEY: &str = "playback:v1";

    thread_local! {
        /// The file whose record this app keeps current, as `remember.js`'s `fileId`.
        static FILE_ID: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    pub fn read() -> Result<Option<String>, String> {
        Ok(browser::local_get(PLAYBACK_KEY))
    }

    pub fn forget() {
        crate::platform::check_ui_thread("memory");
        FILE_ID.with(|f| *f.borrow_mut() = None);
        browser::local_remove(PLAYBACK_KEY);
    }

    pub fn remember(json: &str, restored: bool) -> Result<(), String> {
        let record: Snapshot = serde_json::from_str(json).map_err(|e| e.to_string())?;
        crate::platform::check_ui_thread("memory");
        FILE_ID.with(|f| *f.borrow_mut() = Some(record.file_id));
        if !restored {
            browser::local_set(PLAYBACK_KEY, json);
        }
        Ok(())
    }

    #[allow(clippy::cast_possible_truncation)]
    pub fn save_progress(
        title: Option<String>,
        artist: Option<String>,
        duration: f64,
        seconds: f64,
    ) {
        if !seconds.is_finite() {
            return;
        }
        crate::platform::check_ui_thread("memory");
        let current = FILE_ID.with(|f| f.borrow().clone());
        let Some(mut record) = parse(browser::local_get(PLAYBACK_KEY).as_deref()) else {
            return;
        };
        if record.v != VERSION || current.as_deref() != Some(record.file_id.as_str()) {
            return;
        }
        record.title = title.or(record.title);
        record.artist = artist.or(record.artist);
        if duration.is_finite() && duration > 0.0 {
            record.duration = duration;
        }
        record.position = seconds;
        record.saved_at = browser::epoch_ms() as i64;
        if let Ok(json) = serde_json::to_string(&record) {
            browser::local_set(PLAYBACK_KEY, &json);
        }
    }
}

/// A stored record, if it is this version's and names a file. A finished
/// track starts over.
#[must_use]
pub fn parse(raw: Option<&str>) -> Option<Snapshot> {
    let raw = raw.filter(|r| !r.trim().is_empty())?;
    let mut s: Snapshot = serde_json::from_str(raw).ok()?;
    if s.v != VERSION || s.file_id.trim().is_empty() {
        return None;
    }
    if !(s.duration.is_finite() && s.duration > 0.0) {
        s.duration = 0.0;
    }
    if !(s.position.is_finite() && s.position > 0.0) {
        s.position = 0.0;
    }
    if s.duration > 0.0 && s.position >= s.duration {
        s.position = 0.0;
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_record_and_starts_a_finished_track_over() {
        let s = parse(Some(
            r#"{"v":1,"fileId":"f","title":"T","isWav":true,"duration":10,"position":12,"savedAt":1}"#,
        ));
        assert_eq!(
            s.map(|s| (s.file_id, s.position)),
            Some(("f".to_owned(), 0.0))
        );
    }

    #[test]
    fn keeps_the_artist_and_reads_a_record_without_one() {
        let with = r#"{"v":1,"fileId":"f","title":"T","artist":"A","isWav":true,"duration":10.0,"position":2.0,"savedAt":1}"#;
        let s = parse(Some(with)).expect("a record");
        assert_eq!(s.artist.as_deref(), Some("A"));
        assert_eq!(serde_json::to_string(&s).expect("json"), with);
        let without = with.replace(r#""artist":"A","#, "");
        let s = parse(Some(&without)).expect("a record");
        assert_eq!(s.artist, None);
        assert_eq!(serde_json::to_string(&s).expect("json"), without);
    }

    #[test]
    fn ignores_other_versions_and_junk() {
        assert!(parse(Some(r#"{"v":2,"fileId":"f","title":null,"isWav":false,"duration":1,"position":0,"savedAt":0}"#)).is_none());
        assert!(parse(Some("not json")).is_none());
        assert!(parse(None).is_none());
    }
}
