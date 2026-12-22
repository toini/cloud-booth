//! The layout's Cast and remote-control pieces: `CastButton.razor`,
//! `RemoteToggle.razor` and `CastBar.razor`.

use dioxus::prelude::*;
use tgd_core::models::track_time;

use crate::notify;
use crate::services::player::PlaybackState;
use crate::services::{cast, remote, remote_bridge};

const CAST_ICON: &str = "M1 18v3h3c0-1.66-1.34-3-3-3zm0-4v2c2.76 0 5 2.24 5 5h2c0-3.87-3.13-7-7-7zm0-4v2c4.42 0 8 3.58 8 8h2c0-5.52-4.48-10-10-10zm20-7H3c-1.1 0-2 .9-2 2v3h2V5h18v14h-7v2h7c1.1 0 2-.9 2-2V5c0-1.1-.9-2-2-2z";
const CAST_CONNECTED_ICON: &str = "M1 18v3h3c0-1.66-1.34-3-3-3zm0-4v2c2.76 0 5 2.24 5 5h2c0-3.87-3.13-7-7-7zm18-7H5v1.63c3.96 1.28 7.09 4.41 8.37 8.37H19V7zm-18 3v2c4.42 0 8 3.58 8 8h2c0-5.52-4.48-10-10-10zM21 3H3c-1.1 0-2 .9-2 2v3h2V5h18v14h-7v2h7c1.1 0 2-.9 2-2V5c0-1.1-.9-2-2-2z";

/// `CastButton.razor`.
#[component]
pub fn CastButton() -> Element {
    // The Android app has no Cast sender (ADR 20261220-17, "The platform seam"): the system's output
    // switcher covers it, so the button would only ever say "unavailable".
    if cfg!(not(target_arch = "wasm32")) {
        return rsx! {};
    }
    // Loaded without waiting for a click so an already-running session is
    // rejoined on a reload.
    use_effect(cast::ensure_initialized);
    notify::watch_cast();

    let connected = cast::is_connected();
    let state = if connected {
        "connected"
    } else if cast::is_available() {
        "ready"
    } else {
        "unavailable"
    };
    let label = if connected {
        format!(
            "Casting to {} — stop casting",
            cast::device_name().unwrap_or_else(|| "TV".to_owned())
        )
    } else if cast::is_available() {
        "Play on a Cast device".to_owned()
    } else {
        "Casting needs Chrome or Edge on this device".to_owned()
    };
    rsx! {
        button {
            class: "cast-button {state}",
            "data-cast-state": state,
            title: "{label}",
            aria_label: "{label}",
            onclick: crate::platform::on_ui(move |_| {
                if cast::is_connected() {
                    cast::disconnect();
                } else {
                    crate::platform::spawn(cast::connect());
                }
            }),
            svg { view_box: "0 0 24 24", "aria-hidden": "true",
                path { d: if connected { CAST_CONNECTED_ICON } else { CAST_ICON } }
            }
        }
    }
}

/// `RemoteToggle.razor`. Remote control is opt-in per browser while it is new
/// (ADR 20261018-63 §6). This button also starts the bridge, so it is in the
/// layout on every page.
#[component]
pub fn RemoteToggle() -> Element {
    use_effect(|| {
        crate::platform::spawn(remote_bridge::start());
    });
    notify::watch_remote();

    let enabled = remote::enabled();
    let connected = remote::is_connected();
    let name = remote::me().map(|m| m.name).unwrap_or_default();
    let others = remote::room()
        .map_or(1, |r| r.devices.len())
        .saturating_sub(1);
    let label = if !enabled {
        "Remote control is off. Switch it on to control this browser from another device signed in to the same Google account, or to control another device from here.".to_owned()
    } else if connected {
        format!("Remote control is on as \"{name}\": {others} other device(s) connected")
    } else {
        format!("Remote control is on as \"{name}\": not connected right now")
    };
    let toggle_class = format!(
        "remote-toggle {} {}",
        if enabled { "on" } else { "off" },
        if connected { "connected" } else { "" }
    );
    rsx! {
        button {
            class: "{toggle_class}",
            "data-remote-toggle": "",
            "data-remote-connected": if connected { "true" } else { "false" },
            aria_pressed: if enabled { "true" } else { "false" },
            title: "{label}",
            onclick: crate::platform::on_ui(move |_| {
                crate::platform::spawn(async {
                    remote::set_enabled(!remote::enabled()).await;
                    remote_bridge::evaluate_now().await;
                });
            }),
            span { aria_hidden: "true", "📱" }
            span { class: "remote-toggle-label",
                if enabled {
                    "Remote on"
                } else {
                    "Remote off"
                }
            }
        }
    }
}

/// `CastBar.razor`: only shown while casting.
#[component]
pub fn CastBar() -> Element {
    notify::watch_cast();
    if !cast::is_connected() {
        return rsx! {};
    }
    let playing = cast::state() == PlaybackState::Playing;
    let play_label = if playing { "Pause" } else { "Play" };
    let duration = cast::duration();
    let time = cast::current_time();
    // A zero max collapses the slider to a dead 0-0 range before the device
    // has reported a duration.
    let max = format!("{:.0}", if duration > 0.0 { duration } else { 1.0 });
    let position = format!("{time:.0}");
    rsx! {
        div { class: "cast-bar", role: "status", "data-cast-bar": "",
            span { class: "cast-bar-device",
                span { class: "cast-bar-dot", aria_hidden: "true" }
                {cast::device_name().unwrap_or_else(|| "Cast device".to_owned())}
            }
            if let Some(title) = cast::current_title().filter(|t| !t.is_empty()) {
                span { class: "cast-bar-title", "{title}" }
                button {
                    class: "cast-bar-transport",
                    title: play_label,
                    aria_label: play_label,
                    onclick: crate::platform::on_ui(move |_| cast::play_or_pause()),
                    if playing {
                        "❚❚"
                    } else {
                        "▶"
                    }
                }
                input {
                    class: "cast-bar-seek",
                    r#type: "range",
                    aria_label: "Seek",
                    min: "0",
                    max: "{max}",
                    step: "1",
                    value: "{position}",
                    onchange: crate::platform::on_ui(move |e: Event<FormData>| {
                        if let Ok(seconds) = e.value().parse::<f64>() {
                            cast::seek(seconds);
                        }
                    }),
                }
                span { class: "cast-bar-time",
                    "{track_time::format(Some(time))} / {track_time::format(Some(duration))}"
                }
                button {
                    class: "cast-bar-transport",
                    title: "Stop",
                    aria_label: "Stop",
                    onclick: crate::platform::on_ui(move |_| cast::stop()),
                    "■"
                }
            } else {
                span { class: "cast-bar-title subtle", "Press play on any track to send it here." }
            }
        }
    }
}

/// `CrateNav.razor`: the crates under each Discover genre in the sidebar
/// (ADR 20261025-54, "Crates"): P › Looney Boon Hug Halloween 2026. Shown once
/// Discover has read the log; the sidebar never loads it on its own.
#[component]
pub fn CrateNav() -> Element {
    crate::notify::watch_crates();
    let all: Vec<tgd_core::discover::crates::Crate> = tgd_core::discover::genres::ALL
        .iter()
        .flat_map(|g| crate::services::crates::crates_of(g))
        .collect();
    if all.is_empty() {
        return rsx! {};
    }
    rsx! {
        nav { class: "crate-nav", aria_label: "Discover lists",
            for c in all {
                crate::router::NavLink {
                    key: "{c.id}",
                    class: "crate-nav-link".to_owned(),
                    href: format!("discover/{}/list/{}", c.genre, c.id),
                    prefix: true,
                    title: c.note.clone(),
                    "data-crate-nav": "{c.id}",
                    span { class: "crate-nav-genre", "{c.genre} ›" }
                    " {c.name}"
                }
            }
        }
    }
}
