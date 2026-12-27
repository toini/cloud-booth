//! Spotify (ADR 20261222-46): the connection (`/spotify`) and one list of tracks (`/spotify/liked`,
//! `/spotify/playlist#{id}`).
//!
//! These rows are not the playlist page's: they have no play button of ours, because the only thing Cloud Booth
//! can do with a Spotify track is open it in Spotify.

use dioxus::prelude::*;
use tgd_core::models::track_time;
use tgd_core::spotify::{Kind, Track};

use crate::browser;
use crate::components::spotify_nav::{OutLink, SpotifyLogo};
use crate::notify;
use crate::services::spotify;

/// Where a person removes an app's access: Spotify has no endpoint for it.
const SPOTIFY_APPS: &str = "https://www.spotify.com/account/apps/";
const PRIVACY: &str = "/privacy#spotify";

#[component]
pub fn Connection() -> Element {
    use_hook(|| browser::set_title("Spotify · Cloud Booth"));
    use_hook(|| crate::platform::spawn(spotify::recheck()));
    notify::watch_spotify();
    if !spotify::available() {
        return rsx! {
            p { class: "state-message", "Spotify is not set up for this app or not available on this device." }
        };
    }
    let status = spotify::status();
    if status.is_none() {
        return match spotify::link_problem() {
            None => rsx! {
                p { class: "state-message", role: "status", "Loading…" }
            },
            Some(problem) => rsx! {
                section { class: "spotify-page",
                    SpotifyLogo {}
                    p { class: "spotify-problem", role: "alert", "{problem.0}" }
                    button {
                        class: "spotify-button",
                        r#type: "button",
                        onclick: crate::platform::on_ui(|_| crate::platform::spawn(spotify::refresh_status())),
                        "Try again"
                    }
                }
            },
        };
    }
    let connected = spotify::connected();
    let until = status
        .as_ref()
        .and_then(|s| s.expires_at)
        .map(|s| browser::local_date_time(s as f64 * 1000.0));
    let until = until.as_deref().and_then(|u| u.split(' ').next());
    rsx! {
        section { class: "spotify-page", "data-spotify-connection": if connected { "connected" } else { "none" },
            SpotifyLogo {}
            if connected {
                h1 { "Spotify is connected" }
                p { "Your playlists and liked tracks are in the sidebar. Tracks open and play in Spotify." }
                p { "The connection is for your Google account: every browser, phone and tablet signed in to Cloud Booth with it shows them." }
                if let Some(until) = until {
                    p { class: "spotify-note", "Spotify ends every connection after six months. This one lasts until {until}." }
                }
                button {
                    class: "spotify-button",
                    r#type: "button",
                    onclick: crate::platform::on_ui(|_| crate::platform::spawn(async {
                        spotify::disconnect().await;
                    })),
                    "Disconnect Spotify everywhere"
                }
                p { class: "spotify-note",
                    "This ends the connection on all your browsers and devices. Signing out of Cloud Booth on one of them does not. To remove the app's access at Spotify too, use "
                    OutLink { class: "spotify-link", href: SPOTIFY_APPS, "your Spotify account's list of apps" }
                    "."
                }
            } else if let Some(link) = spotify::linking() {
                h1 { "Sign in to Spotify" }
                p { "Spotify opens in a browser tab. Come back here afterwards: this page notices by itself." }
                OutLink { class: "spotify-button primary", href: link.url, "Continue to Spotify" }
                p { class: "spotify-note", role: "status",
                    "Waiting for Spotify… If the browser asks you to compare a number, it is "
                    strong { "data-spotify-code": "", "{link.code}" }
                    "."
                }
                button {
                    class: "spotify-button",
                    r#type: "button",
                    onclick: crate::platform::on_ui(|_| spotify::cancel_connect()),
                    "Cancel"
                }
            } else {
                h1 {
                    if spotify::ended() { "Spotify needs to be connected again" } else { "Connect Spotify" }
                }
                if spotify::ended() {
                    p { "Spotify ended the connection: it does so after six months, or when the app's access is removed." }
                }
                p { "See your Spotify playlists and liked tracks here, and open them in Spotify. The app only reads them." }
                p { "You connect once: all your browsers, phones and tablets signed in to Cloud Booth with this Google account then show them." }
                ul { class: "spotify-limits",
                    li { "Tracks play in Spotify, not in Cloud Booth." }
                    li { "Crossfade, beat matching, EQ, tempo, waveforms, Cast and remote control work with your own files only." }
                }
                p { class: "spotify-note",
                    "By connecting you accept the "
                    OutLink { class: "spotify-link", href: PRIVACY, "terms and privacy policy for Spotify" }
                    "."
                }
                button {
                    class: "spotify-button primary",
                    r#type: "button",
                    onclick: crate::platform::on_ui(|_| crate::platform::spawn(spotify::connect())),
                    "Accept and connect"
                }
            }
            if let Some(problem) = spotify::link_problem() {
                p { class: "spotify-problem", role: "alert", "{problem.0}" }
            }
        }
    }
}

#[component]
pub fn List(list: String) -> Element {
    notify::watch_spotify();
    let key = list.clone();
    let connected = spotify::connected();
    // Also when the connection is made, or known, after the page opened.
    use_effect(use_reactive!(|connected| {
        if connected {
            crate::platform::spawn(spotify::open(key.clone()));
        }
    }));

    let playlist = spotify::playlists()
        .items
        .into_iter()
        .find(|p| p.id == list);
    let (title, url) = if list == "liked" {
        (
            "Liked tracks".to_owned(),
            Some("https://open.spotify.com/collection/tracks".to_owned()),
        )
    } else {
        playlist.map_or_else(
            || ("Spotify playlist".to_owned(), None),
            |p| (p.name, p.url),
        )
    };
    let page_title = format!("{title} · Spotify · Cloud Booth");
    use_effect(use_reactive!(|page_title| browser::set_title(&page_title)));

    if !connected {
        return rsx! {
            Connection {}
        };
    }

    let loaded = spotify::list(&list);
    let shown = loaded.items.len();
    let count = match loaded.total {
        Some(t) if t as usize > shown => format!("{shown} of {t} tracks"),
        Some(_) => format!("{shown} tracks"),
        None => String::new(),
    };
    let more = list.clone();
    rsx! {
        section { class: "spotify-page", "data-spotify-list": "{list}",
            header { class: "spotify-header",
                SpotifyLogo {}
                div { class: "spotify-heading",
                    h1 { title: "{title}", "{title}" }
                    span { class: "spotify-note", "{count}" }
                }
                if let Some(url) = url {
                    OutLink { class: "spotify-button", href: url, "OPEN SPOTIFY" }
                }
            }
            p { class: "spotify-note", "These tracks play in Spotify. Mixing, waveforms and Cast work with your own files only." }
            if shown > 0 {
                table { class: "spotify-table",
                    thead {
                        tr {
                            th { "Title" }
                            th { "Artist" }
                            th { class: "wide", "Album" }
                            th { class: "wide", "Time" }
                            th { span { class: "visually-hidden", "Open" } }
                        }
                    }
                    tbody {
                        for (i, track) in loaded.items.into_iter().enumerate() {
                            Row { key: "{i}", track }
                        }
                    }
                }
            }
            if loaded.loading {
                p { class: "spotify-note", role: "status", "Loading from Spotify…" }
            } else if let Some(problem) = loaded.problem {
                p { class: "spotify-problem", role: "alert", "{problem.0}" }
                button {
                    class: "spotify-button",
                    r#type: "button",
                    onclick: crate::platform::on_ui(move |_| crate::platform::spawn(spotify::load_more(more.clone()))),
                    "Try again"
                }
            } else if loaded.next.is_some() {
                button {
                    class: "spotify-button",
                    r#type: "button",
                    onclick: crate::platform::on_ui(move |_| crate::platform::spawn(spotify::load_more(more.clone()))),
                    "Load more"
                }
            } else if shown == 0 && loaded.total.is_some() {
                p { class: "state-message", "This list is empty, or Spotify doesn't show its tracks to other apps." }
            }
        }
    }
}

/// Why a row has no link, or what to know before opening it.
fn remark(track: &Track) -> Option<&'static str> {
    match (track.kind, track.restriction.as_deref()) {
        (Kind::Gone, _) => Some("No longer on Spotify"),
        (Kind::Local, _) => Some("A local file in Spotify: plays only on the computer that has it"),
        (_, Some("market")) => Some("Not available in your country"),
        (_, Some("product")) => Some("Not included in your Spotify plan"),
        (_, Some("explicit")) => Some("Blocked by your explicit content setting"),
        (_, Some(_)) => Some("Not playable right now"),
        (Kind::Episode, None) => Some("Podcast episode"),
        (Kind::Track, None) => None,
    }
}

#[component]
fn Row(track: Track) -> Element {
    let remark = remark(&track);
    let title = if track.title.is_empty() {
        "Unknown track"
    } else {
        &track.title
    };
    #[allow(clippy::cast_precision_loss)] // a track is not 2^52 ms long
    let time = track
        .duration_ms
        .map(|ms| track_time::format(Some(ms as f64 / 1000.0)))
        .unwrap_or_default();
    let label = format!("Play {title} on Spotify");
    let class = if track.url.is_none() {
        "unavailable"
    } else {
        ""
    };
    rsx! {
        tr { class, "data-spotify-row": "",
            td { class: "title", title: "{title}",
                if track.explicit { span { class: "spotify-explicit", title: "Explicit", "E" } }
                "{title}"
                if let Some(remark) = remark { small { "{remark}" } }
            }
            td { title: "{track.artists}", "{track.artists}" }
            td { class: "wide", title: "{track.album}", "{track.album}" }
            td { class: "wide time", "{time}" }
            td { class: "open",
                if let Some(url) = track.url.clone() {
                    OutLink { class: "spotify-button small", href: url, label, "PLAY ON SPOTIFY" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_without_a_link_always_says_why() {
        let track = |kind, restriction: Option<&str>| Track {
            kind,
            title: String::new(),
            artists: String::new(),
            album: String::new(),
            duration_ms: None,
            explicit: false,
            restriction: restriction.map(str::to_owned),
            url: None,
        };
        assert!(remark(&track(Kind::Gone, None)).is_some());
        assert!(remark(&track(Kind::Local, None)).is_some());
        assert_eq!(
            remark(&track(Kind::Track, Some("something new"))),
            Some("Not playable right now")
        );
        assert_eq!(remark(&track(Kind::Track, None)), None);
    }
}
