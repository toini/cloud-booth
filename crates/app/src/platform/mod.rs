//! The platform seam (ADR 20261220-17, amendment "The platform seam"): everything the app asks of the
//! place it runs in, behind one API with two implementations chosen at compile time.
//!
//! - [`web`] (`target_arch = "wasm32"`): the browser through `web-sys` and the JS glue. This is the code
//!   the web build always ran; the e2e suite in `tests/e2e` holds it to the Blazor client's behaviour.
//! - [`native`] (every other target): Android, where the Rust runs natively and the WebView only renders,
//!   and the host, where `cargo test` runs. Storage is a file, HTTP is reqwest, history is a stack in
//!   memory, and the DOM is reached through `document::eval`. What only Android has (the token, the
//!   player) goes through `crate::android::bridge`; on the host those answer "not available".
//!
//! `web-sys`, `js-sys` and `wasm-bindgen` are wasm32-only dependencies, so a browser call that bypasses
//! this module does not compile for Android.
//!
//! The call sites keep their names: `browser::local_get`, `http::get`, `router::navigate` and the rest
//! re-export or wrap what is here.

use std::future::Future;

#[cfg(target_arch = "wasm32")]
pub mod web;
#[cfg(target_arch = "wasm32")]
pub use web as imp;

#[cfg(not(target_arch = "wasm32"))]
pub mod native;
#[cfg(not(target_arch = "wasm32"))]
pub use native as imp;

pub use imp::{
    epoch_ms, focus_selector, local_get, local_parts, local_remove, local_set, log, now_ms, random,
    session_get, session_remove, set_title, sleep,
};

/// Runs a task that outlives the component that started it, on the UI thread: the services keep their
/// state in `thread_local!`s, so every task must run where the UI does.
pub fn spawn(fut: impl Future<Output = ()> + 'static) {
    imp::spawn(fut);
}

/// A tripwire for the services' state accessors (see [`on_ui`]); nothing on the web, which has one thread.
#[inline]
pub fn check_ui_thread(service: &'static str) {
    #[cfg(not(target_arch = "wasm32"))]
    native::check_ui_thread(service);
    #[cfg(target_arch = "wasm32")]
    let _ = service;
}

/// Wraps an event handler so it runs on the UI thread, where the services keep their state.
///
/// On the web this is the handler itself. On Android dioxus-desktop calls handlers on the WebView's
/// request thread, while renders and tasks run on the event-loop thread; the services' `thread_local!`
/// state would split in two. Called off the UI thread, the wrapper hands the call to a task, which runs on
/// the UI thread. A handler that must cancel the event (`prevent_default`) does that before it needs any
/// service state.
#[cfg(target_arch = "wasm32")]
pub fn on_ui<E: 'static>(f: impl FnMut(E) + 'static) -> impl FnMut(E) + 'static {
    f
}

/// See the web version.
#[cfg(not(target_arch = "wasm32"))]
pub fn on_ui<E: 'static>(f: impl FnMut(E) + 'static) -> impl FnMut(E) + 'static {
    let f = std::rc::Rc::new(std::cell::RefCell::new(f));
    move |e: E| {
        if native::on_ui_thread() {
            (f.borrow_mut())(e);
        } else {
            let f = std::rc::Rc::clone(&f);
            spawn(async move { (f.borrow_mut())(e) });
        }
    }
}

/// Runs `f` on the UI thread: now when this is it, else as a task. For the part of an event handler that
/// comes after a synchronous `stop_propagation` or `prevent_default` (see [`on_ui`]).
pub fn ui(f: impl FnOnce() + 'static) {
    #[cfg(not(target_arch = "wasm32"))]
    if !native::on_ui_thread() {
        spawn(async move { f() });
        return;
    }
    f();
}

/// The current time as ISO 8601 in UTC, as `new Date().toISOString()` writes it.
#[must_use]
pub fn iso_now() -> String {
    iso_from_epoch_ms(epoch_ms())
}

/// `new Date(ms).toISOString()`: `2026-12-20T10:11:12.345Z`.
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn iso_from_epoch_ms(ms: f64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .unwrap_or_default()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_like_to_iso_string() {
        assert_eq!(iso_from_epoch_ms(0.0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            iso_from_epoch_ms(1_766_225_472_345.0),
            "2025-12-20T10:11:12.345Z"
        );
    }
}
