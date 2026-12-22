//! `DiscoverFeatures`: Discover features that are off unless switched on in
//! this browser. SoundCloud (ADR 20261025-54 §13.4) is one: Toni buys on
//! Bandcamp or Beatport, and SoundCloud sells nothing, so its finding, its
//! widget and its links stay hidden. To bring it back in a browser:
//! `localStorage.setItem("discover.soundcloud", "on")` and reload.

use std::cell::Cell;

use crate::browser;

pub const SOUND_CLOUD_KEY: &str = "discover.soundcloud";

thread_local! {
    static SOUND_CLOUD: Cell<Option<bool>> = const { Cell::new(None) };
}

/// SoundCloud in crates: "Try SoundCloud", its search link, its widget,
/// SoundCloud URLs in the paste box. Read once per page load.
#[must_use]
pub fn sound_cloud() -> bool {
    crate::platform::check_ui_thread("discover_features");
    SOUND_CLOUD.with(|c| {
        c.get().unwrap_or_else(|| {
            let on = browser::local_get(SOUND_CLOUD_KEY).as_deref() == Some("on");
            c.set(Some(on));
            on
        })
    })
}
