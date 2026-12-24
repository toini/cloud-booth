//! The Android app: phone, tablet and Google TV (ADR 20261220-17 §1 and §5, amendment "The platform seam").
//!
//! It runs the web UI's own pages (`crate::App`): the services reach the device through the platform seam
//! (`crate::platform::native`), and this module only starts and frames them:
//!
//! - **Start**: the bridge to `android/media` ([`bridge`]) on the Dioxus thread, an intent's development
//!   sign-in if it has one, then the seam's environment (files folder, server, Drive base).
//! - **Playback** goes through the Media3 `PlaybackService` (`services/audio.rs`), never an `<audio>` element:
//!   so the lock screen and notification controls, playback with the screen off and the TV remote's media keys
//!   all work.
//! - **Sign-in** is [`sign_in::SignInPage`], the `/login` page here: pairing from a signed-in browser, as in the
//!   car app (ADR 20261220-52, amendment 2026-12-21). It shows a code and a QR code of the website's approve page
//!   and polls until it is approved. Debug builds also have the development sign-in.
//! - **Back** goes back in the app's history (`router::back`), and leaves the app at its first page.
//! - **TV** (Android's UI mode): the wide layout, a focus ring and D-pad navigation (`nav.js`).
//! - **Lifecycle**: this process ends whenever the activity is destroyed, with tao's event loop ([`end_process`]); the
//!   media service runs in a process of its own and plays on. When the system drops the activity and starts it
//!   again, the page the user was on comes back from the activity's saved state (`bridge::restored_ui_state`).
//!   A second activity in this process (a relaunch that clears the task) gets a fresh process: `OneActivityApp` in
//!   `android/media`.
//! - **Text size** follows the system font size, live too (the WebView's text zoom, set by `MediaBridge`).

pub mod bridge;
pub mod sign_in;

use dioxus::mobile::{Config, tao::event::Event};
use dioxus::prelude::*;

use crate::platform::native::{self as platform, Environment};

/// The colour scheme tokens, shared with the web app (docs/specs/ux-devices.md).
const SCHEMES: Asset = asset!("/assets/css/schemes.css");
const NAV_JS: &str = include_str!("nav.js");
/// A classic script on the web (`index.html`); here it goes into the page once at start.
const TABLE_RESIZE_JS: &str = include_str!("../../js/table-resize.js");

// The web's stylesheets, in `index.html`'s order, then Android's own few rules.
const BOOTSTRAP: Asset = asset!("/assets/lib/bootstrap/dist/css/bootstrap.min.css");
const APP_CSS: Asset = asset!("/assets/css/app.css");
const THEME_CSS: Asset = asset!("/assets/css/traktor-theme.css");
const SIDEBAR_CSS: Asset = asset!("/assets/css/sidebar.css");
const PLAYLIST_CSS: Asset = asset!("/assets/css/playlist.css");
const CAST_CSS: Asset = asset!("/assets/css/cast.css");
const REMOTE_CSS: Asset = asset!("/assets/css/remote.css");
const BUFFER_CSS: Asset = asset!("/assets/css/buffer.css");
const DISCOVER_CSS: Asset = asset!("/assets/css/discover.css");
const CRATES_CSS: Asset = asset!("/assets/css/crates.css");
const SPOTIFY_CSS: Asset = asset!("/assets/css/spotify.css");
const SEARCH_CSS: Asset = asset!("/assets/css/search.css");
const LAYOUT_CSS: Asset = asset!("/assets/css/main-layout.css");
const SHARED_CSS: Asset = asset!("/src/android/shared.css");

pub fn launch() {
    // The event loop's last event, after which tao calls `exit`. A hook in the page would be gone by then.
    let config = Config::new().with_custom_event_handler(|event, _| {
        if matches!(event, Event::LoopDestroyed) {
            end_process();
        }
    });
    dioxus::LaunchBuilder::new().with_cfg(config).launch(Root);
}

/// Ends this process without its exit handlers. tao's `exit` runs them, and they take the graphics driver down while
/// other threads still use it, which aborts (seen on the TV and phone emulators when the app is left). The Java side is out of
/// reach by now: tao has let go of it.
///
/// Not at once: when the app is swiped away while paused, the media service must first hear of it and stop. While this
/// process lives, Android lets it, and then ends both; without it, Android kills the service and starts it again. This is
/// tao's thread, not the main one, and an app opened again meanwhile gets a fresh process (`OneActivityApp`).
fn end_process() {
    std::thread::sleep(std::time::Duration::from_secs(2));
    let _ = rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::KILL);
}

#[derive(Clone, PartialEq)]
enum Start {
    Starting,
    Ready,
    Failed(String),
}

/// The seam's environment from the bridge: where files go, and the server signed in to.
pub async fn configure_platform() {
    let e = bridge::environment().await;
    let dir = |d: String| (!d.is_empty()).then(|| std::path::PathBuf::from(d));
    platform::configure(Environment {
        files_dir: dir(e.files_dir),
        cache_dir: dir(e.cache_dir),
        server: String::new(),
        drive_base: None,
    });
    platform::set_server(&e.server, Some(e.drive));
}

#[component]
fn Root() -> Element {
    let mut start = use_signal(|| Start::Starting);
    let mut tv = use_signal(|| false);

    use_hook(move || {
        crate::platform::native::mark_ui_thread();
        if let Err(e) = bridge::init() {
            start.set(Start::Failed(e));
            return;
        }
        tv.set(bridge::is_television());
        spawn(async move {
            let startup = bridge::startup_sign_in().await;
            configure_platform().await;
            if !startup.ok && !startup.message.is_empty() {
                platform::log(&format!("[start] development sign-in: {}", startup.message));
            }
            // Back on the page the user was on, if the system dropped the activity (and with it this process).
            let restored = bridge::restored_ui_state().await;
            if restored.starts_with('/') {
                crate::router::replace(&restored);
            }
            start.set(Start::Ready);
        });
    });

    // Back and stray media keys, from nav.js; the table resizers, once.
    use_hook(move || {
        platform::run_script(TABLE_RESIZE_JS);
        spawn(async move {
            let mut channel = document::eval(&format!("{NAV_JS}\nawait new Promise(() => {{}});"));
            while let Ok(message) = channel.recv::<String>().await {
                match message.as_str() {
                    "back" => {
                        crate::router::back();
                    }
                    "toggle" => bridge::toggle_playback(),
                    _ => {}
                }
            }
        });
    });

    let class = if tv() { "cb-shared tv" } else { "cb-shared" };
    let body = match start() {
        Start::Starting => rsx! {
            div { class: "app-booting", "Starting…" }
        },
        Start::Failed(message) => rsx! {
            div { class: "app-booting error", "{message}" }
        },
        Start::Ready => rsx! {
            crate::App {}
            RouteHooks {}
        },
    };
    rsx! {
        document::Stylesheet { href: BOOTSTRAP }
        document::Stylesheet { href: SCHEMES }
        document::Stylesheet { href: APP_CSS }
        document::Stylesheet { href: THEME_CSS }
        document::Stylesheet { href: SIDEBAR_CSS }
        document::Stylesheet { href: PLAYLIST_CSS }
        document::Stylesheet { href: CAST_CSS }
        document::Stylesheet { href: REMOTE_CSS }
        document::Stylesheet { href: BUFFER_CSS }
        document::Stylesheet { href: DISCOVER_CSS }
        document::Stylesheet { href: CRATES_CSS }
        document::Stylesheet { href: SPOTIFY_CSS }
        document::Stylesheet { href: SEARCH_CSS }
        document::Stylesheet { href: LAYOUT_CSS }
        document::Stylesheet { href: SHARED_CSS }
        div { class, {body} }
    }
}

/// Back belongs to the app while it has history, and closes the app at its first page. On a TV the D-pad
/// focus goes to the new page.
#[component]
fn RouteHooks() -> Element {
    let route = crate::router::use_route();
    use_effect(use_reactive!(|route| {
        let _ = &route;
        bridge::set_back_enabled(platform::nav_can_go_back());
        // The page, kept with the activity's saved state.
        // Without the fragment: it is a Spotify playlist's id, and nothing of Spotify's is stored.
        let route = crate::router::current();
        bridge::save_ui_state(route.split('#').next().unwrap_or(""));
        document::eval(
            "requestAnimationFrame(() => window.tgdFocusFirst && window.tgdFocusFirst(true));",
        );
    }));
    rsx! {}
}
