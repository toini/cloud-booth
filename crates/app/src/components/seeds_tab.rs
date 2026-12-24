//! `Components/SeedsTab.razor`: the watch list and where seeds come from (ADR
//! 20261025-54 §3): "eti lisää" comments first, a playlist's well-rated
//! tracks, the genre's top lists, or by hand. Only the watch list is ever
//! searched, and only when Toni presses Refresh or adds a seed.

use std::collections::HashSet;

use dioxus::prelude::*;
use tgd_core::discover::names;
use tgd_core::discover::seed_finder::{SeedKind, SeedOrigin};
use tgd_core::discover::state::{Seed, is_watermark};

use crate::components::discover::{CandidateList, RefreshReport, set_safe};
use crate::notify;
use crate::services::discover::{self as service, OutcomeKind, RELEASES_PER_STEP, SeedProgress};

/// The row's anchor, so Listen can link straight to a seed that needs a URL.
#[must_use]
pub fn row_id(seed: &Seed) -> String {
    format!("seed-{}", names::bandcamp_slug_guess(&seed.name))
}

fn origin_label(o: SeedOrigin) -> &'static str {
    match o {
        SeedOrigin::EtiLisaa => "eti lisää",
        SeedOrigin::Playlist => "playlist",
        SeedOrigin::TopList => "top list",
        SeedOrigin::Import => "import",
        SeedOrigin::Manual => "by hand",
    }
}

fn read_note(seed: &Seed, p: &SeedProgress) -> String {
    if p.stopped_at_watermark {
        format!(
            "(stopped at your heard-through date{})",
            seed.watermark
                .as_deref()
                .map_or(String::new(), |w| format!(" {w}"))
        )
    } else if p.walked < p.refs.len() {
        format!("(stopped after {RELEASES_PER_STEP} pages: Load older reads further back)")
    } else {
        "(all read)".to_owned()
    }
}

/// A seed's text fields.
#[derive(Clone, Copy, PartialEq)]
enum Field {
    Url,
    Watermark,
}

#[component]
pub fn SeedsTab(genre: String) -> Element {
    notify::watch_discover();
    let mut playlist_uuid = use_signal(String::new);
    let mut min_stars = use_signal(|| 4_i32);
    let mut top_count = use_signal(|| 10_usize);
    let mut manual_kind = use_signal(|| SeedKind::Label);
    let mut manual_name = use_signal(String::new);
    let mut manual_url = use_signal(String::new);
    let mut manual_error = use_signal(|| None::<String>);
    let mut bad_watermark = use_signal(HashSet::<String>::new);
    // What is being typed into a seed's field, and which: a redraw writes the fields again, and must not drop it.
    // Read with `peek`: a key press need not draw the table.
    let mut draft = use_signal(|| None::<(Field, String, String)>);
    let shown = move |field: Field, key: &str, saved: Option<&String>| match &*draft.peek() {
        Some((f, k, text)) if *f == field && k == key => text.clone(),
        _ => saved.cloned().unwrap_or_default(),
    };

    let seeds = service::seeds_of(&genre);
    let searching = service::searching();
    let eti: Vec<_> = service::eti_lisaa_candidates()
        .into_iter()
        .filter(|c| c.genre == genre)
        .collect();
    let playlists = service::playlists_of(&genre);
    let top_labels: Vec<_> = service::top_candidates(&genre, SeedKind::Label)
        .into_iter()
        .take(top_count())
        .collect();
    let top_artists: Vec<_> = service::top_candidates(&genre, SeedKind::Artist)
        .into_iter()
        .take(top_count())
        .collect();
    let g = genre.clone();
    let add_manual = move |_| {
        manual_error.set(None);
        let c = service::manual_candidate(manual_kind(), &manual_name(), &g);
        let url = Some(manual_url());
        service::add_and_search(c, url, move |outcome| {
            if outcome.kind == OutcomeKind::NotAdded {
                set_safe(
                    manual_error,
                    Some(format!("{}: {}", outcome.name, outcome.text)),
                );
                return;
            }
            set_safe(manual_name, String::new());
            set_safe(manual_url, String::new());
        });
    };

    rsx! {
        div { class: "discover-seeds",
            p { class: "discover-help", "data-seeds-help": "",
                "Discover looks on Bandcamp for new releases from the labels and artists on your "
                strong { "watch list" }
                ", and only when you press Refresh (here or on Listen) or add one. Everything under "
                strong { "Suggestions" }
                " is just that: it is not searched until you add it."
            }
            RefreshReport { genre: genre.clone() }

            section { class: "discover-section", "data-section": "watch-list",
                h2 { "Watch list " span { class: "discover-count", "{seeds.len()}" } }
                p { class: "discover-hint", "Searched when you refresh: releases newer than each seed's “heard through” date go to Listen." }
                if seeds.is_empty() {
                    p { class: "discover-hint", "You are not watching anything in {genre} yet. Add a suggestion below." }
                } else {
                    table { class: "discover-table",
                        thead {
                            tr { th { "Seed" } th { "Bandcamp page" } th { "Heard through" } th { "Last check" } th {} }
                        }
                        tbody {
                            for seed in seeds.iter().cloned() {
                                {
                                    let p = service::progress_of(&seed.key);
                                    let offer = service::heard_through_offer(&seed);
                                    let key = seed.key.clone();
                                    let no_url = seed.bandcamp_url.as_deref().is_none_or(|u| u.trim().is_empty());
                                    let labels = service::watched_labels_of(seed.kind, &seed.name, &seed.genre);
                                    let via = if labels.is_empty() { String::new() } else { format!(" Its releases appear via {}.", labels.join(", ")) };
                                    let (k1, k2, k3, k4, k5, k6, k7, k8) = (key.clone(), key.clone(), key.clone(), key.clone(), key.clone(), key.clone(), key.clone(), key.clone());
                                    let (k9, k10) = (key.clone(), key.clone());
                                    let force = !p.refs.is_empty();
                                    let release_count = service::release_count(&seed.key);
                                    let bad = bad_watermark.read().contains(&seed.key);
                                    let guess_host = service::host_of(&service::guess_url(&seed.name));
                                    let kind_attr = format!("{:?}", seed.kind);
                                    let origin_attr = format!("{:?}", seed.origin);
                                    rsx! {
                                        tr { key: "{key}", id: "{row_id(&seed)}", "data-seed": "{seed.name}", "data-seed-kind": "{kind_attr}", "data-seed-origin": "{origin_attr}",
                                            td {
                                                span {
                                                    class: if seed.origin == SeedOrigin::EtiLisaa { "discover-badge eti" } else { "discover-badge " },
                                                    title: seed.reason.clone(),
                                                    "{origin_label(seed.origin)}"
                                                }
                                                " "
                                                span { class: "discover-seed-name", "{seed.name}" }
                                                " "
                                                span { class: "discover-row-meta", if seed.kind == SeedKind::Label { "label" } else { "artist" } }
                                            }
                                            td {
                                                if seed.not_on_bandcamp {
                                                    span { class: "discover-hint", "data-not-on-bandcamp": "", "Not on Bandcamp: Refresh skips it.{via}" }
                                                    button { class: "discover-button subtle", "data-set-url": "", onclick: crate::platform::on_ui(move |_| service::set_seed_url(&k1, None)), "Set a URL" }
                                                } else {
                                                    input {
                                                        class: "discover-input",
                                                        "data-seed-url": "",
                                                        placeholder: "https://….bandcamp.com",
                                                        value: shown(Field::Url, &key, seed.bandcamp_url.as_ref()),
                                                        oninput: move |e| draft.set(Some((Field::Url, k9.clone(), e.value()))),
                                                        onchange: crate::platform::on_ui(move |e: Event<FormData>| {
                                                            draft.set(None);
                                                            service::set_seed_url(&k2, Some(&e.value()));
                                                        }),
                                                    }
                                                    if no_url {
                                                        span { class: "discover-warn", "data-no-url": "", "No Bandcamp page yet, so this seed finds nothing. Paste one, or:" }
                                                        button { class: "discover-button", "data-guess": "", disabled: searching, title: "Checks the page; kept only if it exists",
                                                            onclick: crate::platform::on_ui(move |_| service::guess_seed_url(&k3)),
                                                            "Try {guess_host}"
                                                        }
                                                        button { class: "discover-button subtle", "data-mark-not-on-bandcamp": "", title: "Refresh skips it and says why",
                                                            onclick: crate::platform::on_ui(move |_| service::mark_not_on_bandcamp(&k4)),
                                                            "Not on Bandcamp"
                                                        }
                                                    }
                                                }
                                            }
                                            td {
                                                // A month (OneNote's precision) or a day: "2023-06" or "2026-10-25".
                                                input {
                                                    class: "discover-input month",
                                                    "data-watermark": "",
                                                    value: shown(Field::Watermark, &key, seed.watermark.as_ref()),
                                                    oninput: move |e| draft.set(Some((Field::Watermark, k10.clone(), e.value()))),
                                                    placeholder: "YYYY-MM-DD",
                                                    title: "Heard everything up to this month or day",
                                                    onchange: crate::platform::on_ui(move |e: Event<FormData>| {
                                                        let v = e.value().trim().to_owned();
                                                        bad_watermark.write().remove(&k5);
                                                        if !v.is_empty() && !is_watermark(Some(&v)) {
                                                            bad_watermark.write().insert(k5.clone());
                                                            return;
                                                        }
                                                        draft.set(None);
                                                        service::set_watermark(&k5, (!v.is_empty()).then_some(v));
                                                    }),
                                                }
                                                if bad {
                                                    span { class: "discover-warn", "data-bad-watermark": "", "Use YYYY-MM or YYYY-MM-DD" }
                                                }
                                                if let Some(offer) = offer {
                                                    {
                                                        let o = offer.clone();
                                                        rsx! {
                                                            button { class: "discover-button", "data-heard-through": "{offer}",
                                                                onclick: crate::platform::on_ui(move |_| service::raise_watermark(&k6, &o)),
                                                                "Heard through {offer}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            td { "data-read": "",
                                                if p.listed > 0 {
                                                    span {
                                                        "read "
                                                        span { "data-release-count": "", "{release_count}" }
                                                        " of {p.listed} releases {read_note(&seed, &p)}"
                                                    }
                                                } else {
                                                    span {
                                                        span { "data-release-count": "", "{release_count}" }
                                                        " releases loaded · not checked this session"
                                                    }
                                                }
                                                if p.busy {
                                                    span { class: "discover-hint", "data-busy": "", " {p.message.clone().unwrap_or_default()}" }
                                                }
                                                if let Some(err) = p.error.clone() {
                                                    span { class: "discover-warn", "data-error": "", " {err}" }
                                                }
                                            }
                                            td { class: "discover-row-actions",
                                                button { class: "discover-button", "data-refresh": "", disabled: searching || no_url,
                                                    title: "Look for new releases now",
                                                    onclick: crate::platform::on_ui(move |_| service::refresh_one(&k7, force)),
                                                    "Refresh"
                                                }
                                                if service::has_more(&seed.key) {
                                                    {
                                                        let k = seed.key.clone();
                                                        rsx! {
                                                            button { class: "discover-button", "data-load-older": "", disabled: searching,
                                                                onclick: crate::platform::on_ui(move |_| service::refresh_one(&k, false)),
                                                                "Load older"
                                                            }
                                                        }
                                                    }
                                                }
                                                button { class: "discover-button subtle", "data-remove-seed": "", title: "Stop watching",
                                                    onclick: crate::platform::on_ui(move |_| service::remove_seed(&k8)),
                                                    "✕"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            h2 { class: "discover-suggestions-title", "data-suggestions-title": "", "Suggestions — not searched until you add them" }
            p { class: "discover-hint", "“Add & search” checks the Bandcamp page, adds the seed to the watch list and reads its new releases into Listen." }

            section { class: "discover-section", "data-section": "eti-lisaa",
                h3 { "“Eti lisää” in your comments" }
                if eti.is_empty() {
                    p { class: "discover-hint", "No track in {genre} has a comment asking to search for more." }
                } else {
                    CandidateList { items: eti }
                }
            }

            section { class: "discover-section", "data-section": "from-playlist",
                h3 { "From a playlist's best tracks" }
                div { class: "discover-toolbar",
                    select {
                        class: "discover-input",
                        "data-playlist": "",
                        value: "{playlist_uuid}",
                        onchange: move |e| playlist_uuid.set(e.value()),
                        option { value: "", "Pick a playlist…" }
                        for (uuid, name) in playlists {
                            option { key: "{uuid}", value: "{uuid}", selected: playlist_uuid() == uuid, "{name}" }
                        }
                    }
                    label { class: "discover-hint",
                        "rated at least "
                        select {
                            class: "discover-input",
                            "data-min-stars": "",
                            value: "{min_stars}",
                            onchange: move |e| min_stars.set(e.value().parse().unwrap_or(4)),
                            for s in (1..=5).rev() {
                                option { key: "{s}", value: "{s}", selected: min_stars() == s, "{s}★" }
                            }
                        }
                    }
                }
                if !playlist_uuid().is_empty() {
                    {
                        let from = service::playlist_candidates(&playlist_uuid(), min_stars());
                        let labels = from.iter().filter(|c| c.kind == SeedKind::Label).count();
                        let artists = from.iter().filter(|c| c.kind == SeedKind::Artist).count();
                        rsx! {
                            p { class: "discover-hint", "data-playlist-summary": "", "{labels} labels, {artists} artists." }
                            CandidateList { items: from }
                        }
                    }
                }
            }

            section { class: "discover-section", "data-section": "top-lists",
                h3 { "Top of {genre} in your collection" }
                p { class: "discover-hint", "Two or more tracks, or one rated 4★ or more, in {genre}'s playlists. Ranked by 4★ tracks, plays and how recent." }
                div { class: "discover-columns",
                    div {
                        h4 { "Labels" }
                        CandidateList { items: top_labels, show_score: true }
                    }
                    div {
                        h4 { "Artists" }
                        CandidateList { items: top_artists, show_score: true }
                    }
                }
                if top_count() < 30 {
                    button { class: "discover-button", onclick: move |_| top_count.set(30), "Show more" }
                }
            }

            section { class: "discover-section", "data-section": "by-hand",
                h3 { "Add by hand" }
                div { class: "discover-toolbar",
                    select {
                        class: "discover-input",
                        "data-manual-kind": "",
                        onchange: crate::platform::on_ui(move |e: Event<FormData>| manual_kind.set(if e.value() == "Artist" { SeedKind::Artist } else { SeedKind::Label })),
                        option { value: "Label", selected: manual_kind() == SeedKind::Label, "Label" }
                        option { value: "Artist", selected: manual_kind() == SeedKind::Artist, "Artist" }
                    }
                    input { class: "discover-input", "data-manual-name": "", placeholder: "Name", value: "{manual_name}",
                        onchange: move |e| manual_name.set(e.value()),
                    }
                    input { class: "discover-input", "data-manual-url": "", placeholder: "https://….bandcamp.com", value: "{manual_url}",
                        onchange: move |e| manual_url.set(e.value()),
                    }
                    button { class: "discover-button", "data-manual-add": "", disabled: searching || manual_name().trim().is_empty(),
                        onclick: crate::platform::on_ui(add_manual),
                        "Add & search"
                    }
                }
                p { class: "discover-hint", "With no URL the name is tried as <name>.bandcamp.com. Nothing is added if the page does not exist." }
                if let Some(err) = manual_error() {
                    p { class: "discover-warn", "data-manual-error": "", "{err}" }
                }
            }
        }
    }
}
