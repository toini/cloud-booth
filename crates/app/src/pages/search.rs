//! The search page: one box over the loaded collection (`tgd_core::search`). Playlists found by name come first,
//! then the tracks, then the playlists that hold them.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use dioxus::prelude::*;
use tgd_core::models::track_time;
use tgd_core::nml::{Collection, TRAKTOR_ROOT_NODE_NAME, Track};
use tgd_core::search::{Index, PlaylistHit, Results};

use crate::browser::{self, Stopwatch, perf};
use crate::components::audio_track::AudioTrack;
use crate::notify;
use crate::pages::playlist::{format_bpm, stars_of};
use crate::services::drive::DriveError;
use crate::services::player::{self, RowRef};
use crate::services::{auth, collection, errors, search};

/// Tracks shown at first: few enough to reach the playlists below them, and to draw at every key.
const TRACKS_SHOWN: usize = 20;
/// How many more each "Show more" adds.
const TRACKS_MORE: usize = 50;
/// Playlists shown in a section before "Show all": the tracks stay in sight.
const PLAYLISTS_SHOWN: usize = 4;
/// The Drive files are looked up when the typing pauses, not at every key.
const PAUSE: Duration = Duration::from_millis(200);

/// Equal only to the very same collection.
#[derive(Clone)]
struct Ready {
    collection: Rc<Collection>,
    index: Rc<Index>,
}

impl PartialEq for Ready {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.collection, &other.collection)
    }
}

#[derive(Clone, PartialEq)]
enum Load {
    Loading,
    Failed(String),
    Ready(Ready),
}

#[component]
pub fn Search() -> Element {
    use_hook(|| browser::set_title("Search · Cloud Booth"));
    let first_query = use_hook(search::query);
    let mut query = use_signal({
        let q = first_query.clone();
        move || q
    });
    let mut load = use_signal(|| Load::Loading);
    let mut shown = use_signal(|| TRACKS_SHOWN);
    // Bumped when rows were looked up; they live in services/search.rs.
    let mut looked_up = use_signal(|| 0_u64);
    let mut token = use_signal(|| None::<String>);

    use_effect(move || {
        let round = notify::watch_reload();
        load.set(Load::Loading);
        spawn(async move {
            let result = collection::get_collection().await;
            if round != notify::reload_count() {
                return;
            }
            load.set(match result {
                Ok(collection) => Load::Ready(Ready {
                    index: search::index_of(&collection),
                    collection,
                }),
                // The sidebar reports it, and sends an ended session to sign in.
                Err(e) => Load::Failed(e.to_string()),
            });
        });
    });

    let results = use_memo(move || {
        let Load::Ready(ready) = &*load.read() else {
            return Rc::new(Results::default());
        };
        let watch = Stopwatch::start();
        let results = ready.index.search(&query.read());
        // Counts only: what is searched for is in no log.
        perf(
            "search",
            watch,
            Some(&format!(
                "{} tracks, {} playlists",
                results.tracks.len(),
                results.playlists.len()
            )),
        );
        Rc::new(results)
    });

    // Another query starts from the top of its own results.
    use_effect(move || {
        search::set_query(&query.read());
        shown.set(TRACKS_SHOWN);
    });

    let offered = use_hook(|| Rc::new(Cell::new(None::<String>)));
    let withdraw = Rc::clone(&offered);
    use_drop(move || {
        if let Some(id) = withdraw.take() {
            player::withdraw_offer(&id);
        }
    });

    let generation = use_hook(|| Rc::new(Cell::new(0_u64)));
    use_effect(move || {
        let tracks: Vec<usize> = results
            .read()
            .tracks
            .iter()
            .take(shown())
            .copied()
            .collect();
        generation.set(generation.get() + 1);
        let Load::Ready(Ready { collection, .. }) = load.read().clone() else {
            return;
        };
        if tracks.is_empty() {
            return;
        }
        let (mine, generation) = (generation.get(), Rc::clone(&generation));
        let offered = Rc::clone(&offered);
        spawn(async move {
            browser::sleep(PAUSE).await;
            if generation.get() != mine {
                return;
            }
            let Some(t) = auth::get_token().await.filter(|t| !t.is_empty()) else {
                auth::handle_expired(Some(search::PATH)).await;
                return;
            };
            token.set(Some(t.clone()));
            if let Err(e) = search::look_up(&collection, &tracks, &t).await {
                if generation.get() == mine {
                    fail(e).await;
                }
                return;
            }
            looked_up += 1;
            if generation.get() != mine {
                return;
            }
            // Playing a result goes on with the ones after it.
            let rows: Vec<_> = tracks.iter().filter_map(|&t| search::row(t)).collect();
            let id = search::next_queue_id();
            player::offer_queue(&id, &rows);
            offered.set(Some(id));
        });
    });

    let results = results.read().clone();
    let _ = looked_up();
    let typed = !query.read().trim().is_empty();

    let body = match load.read().clone() {
        Load::Loading => {
            notify::watch_collection();
            let step = collection::loading_step();
            rsx! {
                p { class: "search-status", role: "status", "{step}" }
            }
        }
        Load::Failed(message) => rsx! {
            p { class: "state-message error", role: "alert", "{message}" }
        },
        Load::Ready(_) if !typed => rsx! { Hints {} },
        Load::Ready(ready) => {
            let collection = Rc::clone(&ready.collection);
            let (named, holding): (Vec<_>, Vec<_>) =
                results.playlists.iter().copied().partition(|p| p.by_name);
            let status = status(&results);
            let track_count = results.tracks.len();
            let tracks: Vec<usize> = results.tracks.iter().take(shown()).copied().collect();
            rsx! {
                p { class: "search-status", role: "status", "data-approximate": results.approximate.then_some("true"), "{status}" }
                div { class: "search-results",
                    if !named.is_empty() {
                        Playlists { heading: "Playlists", hits: named, collection: ready.clone() }
                    }
                    if !tracks.is_empty() {
                        section { class: "search-tracks", aria_label: "Tracks",
                            h2 { class: "search-heading", "Tracks" }
                            ul { class: "search-list",
                                for id in tracks {
                                    if let Some(track) = collection.track(id) {
                                        TrackResult {
                                            key: "{id}",
                                            track: track.clone(),
                                            release: collection.album_of(Some(track)).map(str::to_owned),
                                            stars: stars_of(collection.ranking_of(Some(track))),
                                            row: search::row(id).map(RowRef),
                                            token: token(),
                                        }
                                    }
                                }
                            }
                            if track_count > shown() {
                                button {
                                    r#type: "button",
                                    class: "discover-button search-more",
                                    onclick: move |_| shown += TRACKS_MORE,
                                    "Show more tracks"
                                }
                            }
                        }
                    }
                    if !holding.is_empty() {
                        Playlists { heading: "In these playlists", hits: holding, collection: ready.clone() }
                    }
                }
            }
        }
    };

    rsx! {
        div { class: "search-page",
            h1 { class: "visually-hidden", "Search" }
            form {
                class: "search-form",
                role: "search",
                // Enter goes to the first result; on a touch screen that also puts the keyboard away.
                onsubmit: move |e| {
                    e.prevent_default();
                    crate::platform::ui(|| {
                        browser::focus_selector(".search-results a, .search-results button:not([disabled])");
                    });
                },
                input {
                    class: "search-input",
                    r#type: "search",
                    aria_label: "Search tracks and playlists",
                    placeholder: "Title, artist, label, playlist…",
                    autocomplete: "off",
                    autocapitalize: "off",
                    spellcheck: "false",
                    enterkeyhint: "search",
                    // Not `value`: on Android it comes back after the next key, and would undo it.
                    initial_value: "{first_query}",
                    oninput: move |e| query.set(e.value()),
                    // Back to earlier results: they are what is wanted, not the keyboard over them.
                    onmounted: {
                        let focus = first_query.is_empty();
                        move |e: MountedEvent| async move {
                            if focus {
                                let _ = e.set_focus(true).await;
                            }
                        }
                    },
                }
            }
            {body}
        }
    }
}

async fn fail(e: DriveError) {
    if let DriveError::Auth(_) = e {
        errors::report("Google rejected the access token", Some(e.describe()));
        auth::handle_expired(Some(search::PATH)).await;
    } else {
        errors::report("Could not look the tracks up in Drive", Some(e.describe()));
    }
}

fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

fn status(results: &Results) -> String {
    let (tracks, playlists) = (results.tracks.len(), results.playlists.len());
    if tracks == 0 && playlists == 0 {
        return "Nothing in your collection matches.".to_owned();
    }
    let found = format!(
        "{} · {}",
        count(tracks, "track"),
        count(playlists, "playlist")
    );
    if results.approximate {
        format!("No exact match. Close to it: {found}")
    } else {
        found
    }
}

#[component]
fn Hints() -> Element {
    rsx! {
        div { class: "search-hints",
            p { "Any words, in any order: a title, an artist, a release, a label, a genre, a comment, a playlist or its folder." }
            p { "Narrow it down:" }
            dl {
                for (example, meaning) in [
                    ("bpm:120-128", "tempo, also bpm:128 or bpm:>130"),
                    ("key:8A", "key, also as Am or 1m"),
                    ("rating:4+", "stars"),
                    ("added:2024", "the year it was added"),
                    ("label:name", "one field: title, artist, release, label, genre, comment or file"),
                ] {
                    dt { key: "{example}", code { "{example}" } }
                    dd { "{meaning}" }
                }
            }
        }
    }
}

#[component]
fn Playlists(heading: &'static str, hits: Vec<PlaylistHit>, collection: Ready) -> Element {
    let mut all = use_signal(|| false);
    // Other hits start short again.
    let mut shown_for = use_signal(|| hits.clone());
    if *shown_for.peek() != hits {
        shown_for.set(hits.clone());
        all.set(false);
    }
    let c = &collection.collection;
    let playlists: Vec<_> = c
        .folders
        .iter()
        .flat_map(|f| f.playlists.iter().map(move |p| (f, p)))
        .collect();
    let limit = if all() { hits.len() } else { PLAYLISTS_SHOWN };
    rsx! {
        section { class: "search-playlists", aria_label: heading,
            h2 { class: "search-heading", "{heading}" }
            ul { class: "search-list",
                for hit in hits.iter().take(limit) {
                    if let Some((folder, playlist)) = playlists.get(hit.id) {
                        {
                            let folder = folder.name.as_deref().filter(|n| *n != TRAKTOR_ROOT_NODE_NAME);
                            let size = c.playlist_entries(&playlist.uuid).map_or(playlist.tracks.len(), <[_]>::len);
                            let what = if hit.by_name {
                                count(size, "track")
                            } else {
                                format!("{} of {} match", hit.matching_tracks, count(size, "track"))
                            };
                            let detail = folder.map_or_else(|| what.clone(), |f| format!("{f} · {what}"));
                            rsx! {
                                li { key: "{hit.id}", class: "search-playlist", "data-by-name": hit.by_name.to_string(),
                                    a { class: "search-playlist-link", href: "/playlist/{playlist.uuid}",
                                        span { class: "search-icon", aria_hidden: "true", "♫" }
                                        span { class: "search-text",
                                            span { class: "search-title", "{playlist.name}" }
                                            span { class: "search-detail", "{detail}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if hits.len() > limit {
                button {
                    r#type: "button",
                    class: "discover-button search-more",
                    onclick: move |_| all.set(true),
                    "Show all {hits.len()} playlists"
                }
            }
        }
    }
}

#[component]
fn TrackResult(
    track: Track,
    release: Option<String>,
    stars: usize,
    row: Option<RowRef>,
    token: Option<String>,
) -> Element {
    let watched = row.clone();
    let current = use_memo(use_reactive!(|watched| {
        notify::watch_player();
        watched.is_some_and(|r| player::is_current_row(&r.0))
    }));
    let text = |s: &Option<String>| s.clone().filter(|s| !s.trim().is_empty());
    let title = text(&track.title).unwrap_or_else(|| browser::file_name(&track.path).to_owned());
    let detail = [text(&track.artist), text(&release), text(&track.label)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    let bpm = format_bpm(track.bpm.filter(|b| *b > 0.0));
    let key = text(&track.key);
    let length = track_time::format(track.playtime_float);
    rsx! {
        li {
            class: if current() { "search-track currently-playing" } else { "search-track" },
            title: "{track.path}",
            match row {
                Some(row) if row.0.is_playable() => rsx! { AudioTrack { file: row, token } },
                Some(_) => rsx! {
                    span { class: "missing-marker", title: "No matching file in Drive", "—" }
                },
                // Its file is being looked up.
                None => rsx! {
                    button { class: "play-button", disabled: true, aria_label: "Play {title}",
                        span { class: "play-icon", aria_hidden: "true", "▶" }
                    }
                },
            }
            span { class: "search-text",
                span { class: "search-title", "{title}" }
                span { class: "search-detail", "{detail}" }
            }
            span { class: "search-facts",
                if stars > 0 {
                    span { class: "search-stars", role: "img", aria_label: "{stars} of 5 stars", "{stars}★" }
                }
                if !bpm.is_empty() {
                    span { class: "search-bpm", "{bpm} BPM" }
                }
                if let Some(key) = key {
                    span { class: "search-key", "{key}" }
                }
                span { class: "search-length", "{length}" }
            }
        }
    }
}
