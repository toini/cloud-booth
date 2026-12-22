//! The Android app: phone, tablet and Google TV (ADR 20261220-17 §1 and §5).
//!
//! The web modules of this crate call the browser through wasm-bindgen and `web-sys`. Those compile for
//! Android but panic there: on Android the Rust runs natively and the WebView only renders. So this is its
//! own small UI over the media service in `android/media`, reached through [`bridge`]:
//!
//! - **Library**: the media service's browse tree (`BrowseTree.kt`), the same one the car shows: Sets,
//!   Playlists (Traktor's folders), Recent. Playing an entry queues its playlist from there.
//! - **Playback** goes through the Media3 `PlaybackService` (ExoPlayer over cast tickets), never an
//!   `<audio>` element: so the lock screen and notification controls, playback with the screen off and the
//!   TV remote's media keys all work.
//! - **Sign-in**: pairing from a signed-in browser, as in the car app (ADR 20261220-52, amendment
//!   2026-12-21): the screen shows a code and a QR code of the website's approve page, and polls until it is
//!   approved. Debug builds also have the development sign-in.
//! - **Layouts**: a phone column; from 720 CSS px (a tablet either way up) the sidebar and the list side by side;
//!   on a TV (Android's UI mode) the same wide layout at 10-foot size, with a focus ring and D-pad
//!   navigation (`nav.js`). Back goes up one level, then leaves the app.
//! - **Lifecycle**: this process exits whenever the activity is destroyed (tao ends with `process::exit`); the
//!   media service runs in a process of its own and plays on. When the system drops the activity and starts it
//!   again, the place in the tree comes back from the activity's saved state (`bridge::restored_ui_state`).
//! - **Text size** follows the system font size, live too (the WebView's text zoom, set by `MediaBridge`).

mod bridge;

use std::time::Duration;

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use bridge::{Item, PlayerState};

/// The colour scheme tokens, shared with the web app (docs/specs/ux-devices.md); android.css uses them.
const SCHEMES: Asset = asset!("/assets/css/schemes.css");
const CSS: Asset = asset!("/src/android/android.css");
const NAV_JS: &str = include_str!("nav.js");

pub fn launch() {
    dioxus::launch(App);
}

/// One level of the browse tree the user went into.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Crumb {
    id: String,
    title: String,
}

#[derive(Clone, PartialEq)]
enum Load {
    Loading,
    /// The children of the node with this id.
    Ready(String, Vec<Item>),
    Failed(String),
    SignedOut,
}

#[derive(Clone, Copy, PartialEq)]
enum Session {
    Checking,
    SignedOut,
    SignedIn,
}

fn root() -> Crumb {
    Crumb {
        id: "root".to_owned(),
        title: "Library".to_owned(),
    }
}

#[component]
fn App() -> Element {
    let mut session = use_signal(|| Session::Checking);
    let mut fatal = use_signal(|| None::<String>);
    let mut tv = use_signal(|| false);
    let mut stack = use_signal(|| vec![root()]);

    // The bridge first, on this (the Dioxus) thread; then an intent's development sign-in, if any.
    use_hook(move || {
        if let Err(e) = bridge::init() {
            fatal.set(Some(e));
            return;
        }
        tv.set(bridge::is_television());
        spawn(async move {
            let startup = bridge::startup_sign_in().await;
            if !startup.ok && !startup.message.is_empty() {
                fatal.set(Some(startup.message));
            }
            let signed_in = bridge::is_signed_in().await;
            if signed_in {
                // Back where the user was, if the system dropped the activity (and with it this process).
                let restored = bridge::restored_ui_state().await;
                if let Ok(saved) = serde_json::from_str::<Vec<Crumb>>(&restored)
                    && saved.first().is_some_and(|c| c.id == "root")
                {
                    stack.set(saved);
                }
            }
            session.set(if signed_in {
                Session::SignedIn
            } else {
                Session::SignedOut
            });
        });
    });

    // Back and stray media keys, from nav.js.
    use_hook(move || {
        spawn(async move {
            let mut channel = document::eval(&format!("{NAV_JS}\nawait new Promise(() => {{}});"));
            while let Ok(message) = channel.recv::<String>().await {
                match message.as_str() {
                    "back" => {
                        let mut s = stack.write();
                        if s.len() > 1 {
                            s.pop();
                        }
                    }
                    "toggle" => bridge::toggle_playback(),
                    _ => {}
                }
            }
        });
    });

    // Back belongs to the UI below the top level, and closes the app at it.
    use_effect(move || bridge::set_back_enabled(stack.read().len() > 1));
    // The place in the tree, kept with the activity's saved state.
    use_effect(move || {
        if let Ok(json) = serde_json::to_string(&*stack.read()) {
            bridge::save_ui_state(&json);
        }
    });

    let root_class = if tv() { "cb-app tv" } else { "cb-app" };
    let body = match (fatal(), session()) {
        (Some(message), Session::SignedOut | Session::Checking) => rsx! {
            div { class: "state-message error", "{message}" }
            if session() == Session::SignedOut {
                SignIn { on_signed_in: move |()| session.set(Session::SignedIn) }
            }
        },
        (_, Session::Checking) => rsx! {
            div { class: "state-message", "Starting…" }
        },
        (_, Session::SignedOut) => rsx! {
            SignIn {
                on_signed_in: move |()| {
                    fatal.set(None);
                    stack.set(vec![root()]);
                    session.set(Session::SignedIn);
                },
            }
        },
        (_, Session::SignedIn) => rsx! {
            Library {
                stack,
                on_signed_out: move |()| {
                    stack.set(vec![root()]);
                    session.set(Session::SignedOut);
                },
            }
        },
    };
    rsx! {
        document::Stylesheet { href: SCHEMES }
        document::Stylesheet { href: CSS }
        div { class: root_class, {body} }
    }
}

#[component]
fn SignIn(on_signed_in: EventHandler<()>) -> Element {
    let debug = use_hook(bridge::is_debug_build);
    // `adb reverse tcp:8080 tcp:8080` and `tcp:5390` make the host's server and fake Drive these.
    let mut server = use_signal(|| "http://127.0.0.1:8080".to_owned());
    let mut token = use_signal(String::new);
    let mut drive = use_signal(|| "http://127.0.0.1:5390".to_owned());
    let mut status = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut pairing = use_signal(|| None::<bridge::Pairing>);
    // Bumped by every new pairing, so the poll loop of an older one stops.
    let mut generation = use_signal(|| 0u64);

    let mut pair = move |target: String, fake_drive: String| {
        if busy() {
            return;
        }
        busy.set(true);
        status.set("Getting a code…".to_owned());
        let this = generation() + 1;
        generation.set(this);
        spawn(async move {
            let started = bridge::start_pairing(target, fake_drive).await;
            busy.set(false);
            if !started.ok {
                status.set(format!("Could not get a code. {}", started.message));
                return;
            }
            let every = Duration::from_secs(started.interval.max(1));
            status.set("Waiting for the website…".to_owned());
            pairing.set(Some(started));
            loop {
                tokio::time::sleep(every).await;
                if generation() != this {
                    return;
                }
                let polled = bridge::poll_pairing().await;
                match polled.status.as_str() {
                    "signed_in" => {
                        pairing.set(None);
                        status.set(polled.message);
                        on_signed_in.call(());
                        return;
                    }
                    "expired" => {
                        pairing.set(None);
                        status.set("The code expired. Press Sign in for a new one.".to_owned());
                        return;
                    }
                    // Pending, or a network blip: keep polling until the code expires.
                    _ => {}
                }
            }
        });
    };

    let submit = move |_| {
        if busy() {
            return;
        }
        busy.set(true);
        status.set("Signing in…".to_owned());
        spawn(async move {
            let reply = bridge::sign_in_for_development(server(), token(), drive()).await;
            busy.set(false);
            status.set(reply.message.clone());
            if reply.ok {
                on_signed_in.call(());
            }
        });
    };

    rsx! {
        div { class: "sign-in",
            h1 { class: "brand", "Cloud ", span { "Booth" } }
            p { "Plays your Traktor collection from Google Drive." }
            button {
                class: "nav-item primary",
                disabled: busy(),
                onclick: move |_| pair(String::new(), String::new()),
                "Sign in"
            }
            if let Some(p) = pairing() {
                div { class: "pairing",
                    div { class: "pair-code", "{p.code}" }
                    QrCode { rows: p.qr.clone() }
                    p { class: "hint",
                        "On your phone or computer, scan the code or open {page(&p.url)} and enter the code. "
                        "Sign in on the website first if it asks."
                    }
                }
            }
            if debug {
                h2 { "Development sign-in" }
                label { "Server URL"
                    input {
                        class: "nav-item",
                        r#type: "url",
                        value: "{server}",
                        oninput: move |e| server.set(e.value()),
                    }
                }
                label { "Access token (RemoteAuth__FakeUsers)"
                    input {
                        class: "nav-item",
                        r#type: "password",
                        value: "{token}",
                        oninput: move |e| token.set(e.value()),
                    }
                }
                label { "Drive API base (fake Drive, optional)"
                    input {
                        class: "nav-item",
                        r#type: "url",
                        value: "{drive}",
                        oninput: move |e| drive.set(e.value()),
                    }
                }
                button { class: "nav-item primary", disabled: busy(), onclick: submit, "Sign in" }
                button {
                    class: "nav-item",
                    disabled: busy(),
                    onclick: move |_| pair(server(), drive()),
                    "Pair with this server"
                }
            }
            p { class: "status", "{status}" }
        }
    }
}

/// The approve page without its query: what a person types.
fn page(url: &str) -> &str {
    url.split('?').next().unwrap_or(url)
}

/// QR rows (`1` dark) as an SVG with a four-module quiet zone.
#[component]
fn QrCode(rows: Vec<String>) -> Element {
    let size = rows.len() + 8;
    let mut path = String::new();
    for (y, row) in rows.iter().enumerate() {
        for (x, c) in row.chars().enumerate() {
            if c == '1' {
                path.push_str(&format!("M{} {}h1v1h-1z", x + 4, y + 4));
            }
        }
    }
    rsx! {
        svg {
            class: "qr",
            view_box: "0 0 {size} {size}",
            "shape-rendering": "crispEdges",
            rect { width: "{size}", height: "{size}", fill: "#fff" }
            path { d: "{path}", fill: "#000" }
        }
    }
}

#[component]
fn Library(stack: Signal<Vec<Crumb>>, on_signed_out: EventHandler<()>) -> Element {
    let mut player = use_signal(PlayerState::default);
    let mut categories = use_signal(Vec::<Item>::new);

    // The player bar follows the media service.
    use_future(move || async move {
        loop {
            let next = bridge::player_state();
            if *player.peek() != next {
                player.set(next);
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });

    // The sidebar: the tree's top level, once.
    use_future(move || async move {
        let reply = bridge::children("root".to_owned()).await;
        if reply.ok {
            categories.set(reply.items);
        } else if reply.signed_out {
            on_signed_out.call(());
        }
    });

    // The list: whatever the top of the stack is.
    let current = use_memo(move || stack.read().last().cloned().unwrap_or_else(root));
    let list = use_resource(move || async move {
        let id = current().id;
        let reply = bridge::children(id.clone()).await;
        if reply.ok {
            Load::Ready(id, reply.items)
        } else if reply.signed_out {
            Load::SignedOut
        } else {
            Load::Failed(reply.message)
        }
    });
    let current_id = current().id;
    // A resource keeps its last value while it reloads: the list of the level just left.
    let load = match list.read().clone() {
        Some(Load::Ready(id, _)) if id != current_id => Load::Loading,
        Some(load) => load,
        None => Load::Loading,
    };
    let signed_out = load == Load::SignedOut;
    use_effect(use_reactive!(|(signed_out,)| {
        if signed_out {
            on_signed_out.call(());
        }
    }));

    // On a TV, the D-pad focus goes to each new list once it is there (nav.js does nothing elsewhere).
    let shown = matches!(load, Load::Ready(..)).then(|| current_id.clone());
    use_effect(use_reactive!(|(shown,)| {
        if shown.is_some() {
            document::eval(
                "requestAnimationFrame(() => window.tgdFocusFirst && window.tgdFocusFirst(true));",
            );
        }
    }));

    let mut open = move |item: &Item| {
        if item.browsable {
            stack.write().push(Crumb {
                id: item.id.clone(),
                title: item.title.clone(),
            });
        } else if item.playable {
            bridge::play_item(&item.id);
        }
    };

    let depth = stack.read().len();
    let crumbs = stack.read().clone();
    let title = current().title;
    let now_playing = player.read().media_id.clone();

    rsx! {
        div { class: if player.read().media_id.is_empty() && player.read().error.is_empty() { "layout" } else { "layout with-player" },
            nav { class: "sidebar",
                div { class: "sidebar-head", h1 { class: "brand", "Cloud ", span { "Booth" } } }
                for item in categories() {
                    button {
                        key: "{item.id}",
                        class: if crumbs.get(1).is_some_and(|c| c.id == item.id) { "nav-item side-item active" } else { "nav-item side-item" },
                        onclick: move |_| {
                            stack.set(vec![root(), Crumb { id: item.id.clone(), title: item.title.clone() }]);
                        },
                        "{item.title}"
                    }
                }
                div { class: "spacer" }
                button {
                    class: "nav-item side-item sign-out",
                    onclick: move |_| {
                        spawn(async move {
                            bridge::sign_out().await;
                            on_signed_out.call(());
                        });
                    },
                    "Sign out"
                }
            }
            main { class: "main-pane",
                header { class: "top-bar",
                    if depth > 1 {
                        button {
                            class: "nav-item back",
                            "aria-label": "Back",
                            onclick: move |_| {
                                let mut s = stack.write();
                                if s.len() > 1 {
                                    s.pop();
                                }
                            },
                            "‹"
                        }
                    }
                    div { class: "crumbs",
                        for (i, c) in crumbs.iter().enumerate().skip(1).take(depth.saturating_sub(2)) {
                            span { key: "{i}", class: "crumb", "{c.title} › " }
                        }
                        h2 { "{title}" }
                    }
                }
                match load {
                    Load::Loading | Load::SignedOut => rsx! { div { class: "state-message", "Loading…" } },
                    Load::Failed(message) => rsx! { div { class: "state-message error", "{message}" } },
                    Load::Ready(_, items) if items.is_empty() => rsx! {
                        div { class: "state-message",
                            if current_id == "recent" { "Nothing played yet." } else { "Nothing here." }
                        }
                    },
                    Load::Ready(_, items) => rsx! {
                        div { class: "rows",
                            for item in items {
                                button {
                                    key: "{item.id}",
                                    class: row_class(&item, &now_playing),
                                    onclick: {
                                        let item = item.clone();
                                        move |_| open(&item)
                                    },
                                    span { class: "row-main",
                                        span { class: "row-title", "{item.title}" }
                                        if !item.subtitle.is_empty() {
                                            span { class: "row-sub", "{item.subtitle}" }
                                        }
                                    }
                                    if item.browsable {
                                        span { class: "row-end chevron", "›" }
                                    } else if item.duration_ms > 0 {
                                        span { class: "row-end", "{clock(item.duration_ms)}" }
                                    }
                                }
                            }
                        }
                    },
                }
                // The sidebar (and its Sign out) is hidden on a phone, so the top level ends with one.
                if depth == 1 {
                    button {
                        class: "nav-item row sign-out-row",
                        onclick: move |_| {
                            spawn(async move {
                                bridge::sign_out().await;
                                on_signed_out.call(());
                            });
                        },
                        span { class: "row-main", span { class: "row-title", "Sign out" } }
                    }
                }
            }
        }
        PlayerBar { state: player() }
    }
}

fn row_class(item: &Item, now_playing: &str) -> &'static str {
    if item.playable && item.id == now_playing {
        "nav-item row now-playing"
    } else if item.browsable {
        "nav-item row folder"
    } else {
        "nav-item row"
    }
}

#[component]
fn PlayerBar(state: PlayerState) -> Element {
    if state.media_id.is_empty() && state.error.is_empty() {
        return rsx! {};
    }
    let progress = if state.duration_ms > 0 {
        (state.position_ms as f64 / state.duration_ms as f64 * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let play_label = if state.playing { "Pause" } else { "Play" };
    let play_icon = if state.playing { "❚❚" } else { "▶" };
    rsx! {
        footer { class: "player-bar",
            div { class: "progress", div { class: "progress-fill", style: "width: {progress:.2}%" } }
            div { class: "player-row",
                div { class: "player-info",
                    span { class: "player-title", "{state.title}" }
                    span { class: "player-sub",
                        if !state.error.is_empty() {
                            "{state.error}"
                        } else if state.buffering {
                            "Buffering…"
                        } else {
                            "{state.subtitle}"
                        }
                    }
                }
                span { class: "player-time", "{clock(state.position_ms)} / {clock(state.duration_ms)}" }
                div { class: "player-buttons",
                    button {
                        class: "nav-item transport",
                        "aria-label": "Previous",
                        onclick: move |_| bridge::skip_previous(),
                        "⏮"
                    }
                    button {
                        class: "nav-item transport play",
                        "aria-label": play_label,
                        onclick: move |_| bridge::toggle_playback(),
                        "{play_icon}"
                    }
                    button {
                        class: "nav-item transport",
                        "aria-label": "Next",
                        disabled: !state.has_next,
                        onclick: move |_| bridge::skip_next(),
                        "⏭"
                    }
                    button {
                        class: "nav-item transport",
                        "aria-label": "Back 15 seconds",
                        onclick: move |_| bridge::seek((state.position_ms - 15_000).max(0)),
                        "−15"
                    }
                    button {
                        class: "nav-item transport",
                        "aria-label": "Forward 30 seconds",
                        onclick: move |_| bridge::seek(state.position_ms + 30_000),
                        "+30"
                    }
                }
            }
        }
    }
}

/// `m:ss`, or `h:mm:ss` from an hour.
fn clock(ms: i64) -> String {
    let total = ms.max(0) / 1000;
    let (h, m, s) = (total / 3600, (total / 60) % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}
