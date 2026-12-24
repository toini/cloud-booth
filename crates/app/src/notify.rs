//! The services' `Changed` events. Each service owns a revision counter; a
//! component that reads it re-renders when the service bumps it. The counters
//! are signals created by the root component, so a service can bump one from
//! anywhere: a JS callback, a timer or a spawned future.

use std::cell::RefCell;

use dioxus::prelude::*;

#[derive(Clone, Copy)]
pub struct Revisions {
    pub errors: Signal<u64>,
    pub player: Signal<u64>,
    pub collection: Signal<u64>,
    /// The collection must be loaded again: a retry, another file, a sign-out.
    pub reload: Signal<u64>,
    pub cast: Signal<u64>,
    pub remote: Signal<u64>,
    pub route: Signal<String>,
    /// `DiscoverService.Changed` (and its store's).
    pub discover: Signal<u64>,
    /// `CrateService.Changed`: its own progress, plus every Discover change.
    pub crates: Signal<u64>,
    /// The Spotify connection, its lists or a sign-in in progress changed.
    pub spotify: Signal<u64>,
}

thread_local! {
    static REVISIONS: RefCell<Option<Revisions>> = const { RefCell::new(None) };
}

/// Called once by the root component, before anything renders.
pub fn install(revisions: Revisions) {
    crate::platform::check_ui_thread("notify");
    REVISIONS.with(|r| *r.borrow_mut() = Some(revisions));
}

#[must_use]
pub fn revisions() -> Option<Revisions> {
    crate::platform::check_ui_thread("notify");
    REVISIONS.with(|r| *r.borrow())
}

fn bump(pick: impl FnOnce(Revisions) -> Signal<u64>) {
    if let Some(r) = revisions() {
        let mut signal = pick(r);
        // try_write: a bump while the root is being torn down is not worth a panic.
        if let Ok(mut v) = signal.try_write() {
            *v = v.wrapping_add(1);
        }
    }
}

pub fn errors_changed() {
    bump(|r| r.errors);
}

pub fn player_changed() {
    bump(|r| r.player);
}

pub fn collection_changed() {
    bump(|r| r.collection);
}

/// Components that hold the collection load it again.
pub fn collection_reload() {
    bump(|r| r.reload);
}

/// Subscribes the caller to [`collection_reload`]; the count tells one load from the next.
pub fn watch_reload() -> u64 {
    revisions().map_or(0, |r| (r.reload)())
}

/// [`watch_reload`]'s count, without subscribing.
pub fn reload_count() -> u64 {
    revisions().map_or(0, |r| *r.reload.peek())
}

/// Subscribes the calling component to the collection's loading steps and its arrival.
pub fn watch_collection() {
    if let Some(r) = revisions() {
        let _ = (r.collection)();
    }
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub fn cast_changed() {
    bump(|r| r.cast);
}

pub fn remote_changed() {
    bump(|r| r.remote);
}

/// Subscribes the calling component to the Cast session.
pub fn watch_cast() {
    if let Some(r) = revisions() {
        let _ = (r.cast)();
    }
}

/// Subscribes the calling component to the remote-control room.
pub fn watch_remote() {
    if let Some(r) = revisions() {
        let _ = (r.remote)();
    }
}

/// Subscribes the calling component (or memo) to the error list.
pub fn watch_errors() {
    if let Some(r) = revisions() {
        let _ = (r.errors)();
    }
}

/// Subscribes the calling component (or memo) to the player.
pub fn watch_player() {
    if let Some(r) = revisions() {
        let _ = (r.player)();
    }
}

/// Discover's state, store status or progress changed. Crates follow it, as
/// `CrateService` subscribed to `DiscoverService.Changed`.
pub fn discover_changed() {
    bump(|r| r.discover);
    bump(|r| r.crates);
}

/// A crate lookup's progress changed.
pub fn crates_changed() {
    bump(|r| r.crates);
}

pub fn spotify_changed() {
    bump(|r| r.spotify);
}

/// Subscribes the calling component (or memo) to Spotify.
pub fn watch_spotify() {
    if let Some(r) = revisions() {
        let _ = (r.spotify)();
    }
}

/// Subscribes the calling component (or memo) to Discover.
pub fn watch_discover() {
    if let Some(r) = revisions() {
        let _ = (r.discover)();
    }
}

/// Subscribes the calling component (or memo) to Crates (which includes Discover).
pub fn watch_crates() {
    if let Some(r) = revisions() {
        let _ = (r.crates)();
    }
}
