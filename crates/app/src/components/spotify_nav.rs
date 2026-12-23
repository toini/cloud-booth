//! Spotify's own section in the sidebar (ADR 20261222-46 §5): nothing at all until the server has a Spotify
//! client, one link while no account is connected, then liked tracks and playlists.

use dioxus::prelude::*;

use crate::notify;
use crate::router::NavLink;
use crate::services::spotify;

/// Spotify's full logo, unchanged, from its design guidelines. Green only goes on black or white.
const LOGO: Asset = asset!("/assets/spotify/full-logo-green.svg");

/// The attribution every view of Spotify content carries.
#[component]
pub fn SpotifyLogo() -> Element {
    rsx! {
        span { class: "spotify-logo",
            img { src: LOGO, alt: "Spotify" }
        }
    }
}

/// A link out of the app: a new tab on the web, the Spotify app or the browser on Android.
#[component]
pub fn OutLink(
    href: String,
    class: String,
    #[props(default)] label: Option<String>,
    children: Element,
) -> Element {
    #[cfg(not(target_arch = "wasm32"))]
    let target = href.clone();
    rsx! {
        a {
            class,
            href: "{href}",
            target: "_blank",
            rel: "noopener noreferrer",
            aria_label: label,
            onclick: move |e: MouseEvent| {
                #[cfg(target_arch = "wasm32")]
                let _ = e;
                #[cfg(not(target_arch = "wasm32"))]
                {
                    e.prevent_default();
                    let url = crate::platform::native::resolve_url(&target);
                    crate::platform::ui(move || crate::platform::native::open_external(&url));
                }
            },
            {children}
        }
    }
}

#[component]
pub fn SpotifyNav() -> Element {
    use_hook(|| crate::platform::spawn(spotify::start()));
    notify::watch_spotify();
    if !spotify::available() {
        return rsx! {};
    }
    let playlists = spotify::playlists();
    let shown = playlists.items.len();
    rsx! {
        nav { class: "spotify-nav", aria_label: "Spotify", "data-spotify-nav": "",
            div { class: "spotify-nav-head", SpotifyLogo {} }
            if spotify::connected() {
                NavLink { class: "spotify-nav-link", href: "/spotify/liked", "Liked tracks" }
                for p in playlists.items {
                    NavLink {
                        key: "{p.id}",
                        class: "spotify-nav-link",
                        href: format!("/spotify/playlist#{}", p.id),
                        title: p.name.clone(),
                        "{p.name}"
                    }
                }
                if playlists.loading {
                    p { class: "spotify-nav-note", role: "status", "Loading playlists…" }
                } else if let Some(problem) = playlists.problem {
                    p { class: "spotify-nav-note error", role: "alert", "{problem.0}" }
                    button {
                        class: "spotify-nav-link",
                        r#type: "button",
                        onclick: crate::platform::on_ui(|_| crate::platform::spawn(spotify::load_playlists())),
                        "Load again"
                    }
                } else if playlists.next.is_some() {
                    p { class: "spotify-nav-note", "The first {shown} are shown. Open Spotify for the rest." }
                }
                NavLink { class: "spotify-nav-link subtle", href: "/spotify", "Spotify connection" }
            } else if spotify::status().is_none() {
                // Not known yet, or the server did not say: the page has the reason.
                NavLink { class: "spotify-nav-link", href: "/spotify", "Spotify connection" }
            } else {
                NavLink { class: "spotify-nav-link", href: "/spotify",
                    if spotify::ended() { "Reconnect Spotify" } else { "Connect Spotify" }
                }
            }
        }
    }
}
