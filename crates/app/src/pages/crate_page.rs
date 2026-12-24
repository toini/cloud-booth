//! `Pages/CratePage.razor`, `Components/CrateTracksTab.razor` and
//! `Components/CrateShortlistTab.razor`: a crate (ADR 20261025-54, "Crates"),
//! a named list of tracks inside a genre. Tracks: one list to find, hear and
//! judge each track. Shortlist: pass 2 and the buy list. Kept apart from the
//! genre's seed queue, and saved in the same Discover log.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use dioxus::prelude::*;
use tgd_core::discover::api::audio_url;
use tgd_core::discover::crates::{
    self as core_crates, Crate, CrateFilter, CrateItem, CrateItemState, CrateResolution,
    CrateVerdict,
};
use tgd_core::discover::genres;
use tgd_core::discover::state::{Decision, Pass1, TrackState};
use tgd_core::models::playable_item::{self, DiscoverPreview};

use crate::browser;
use crate::components::discover::{
    CrateChips, DiscoverStars, ReportLine, RunReport, SaveStatusBlock, duration, set_safe,
};
use crate::notify;
use crate::pages::discover::{
    is_playing_state, length, open_tab, playing_key, use_discover_load, use_player_key,
};
use crate::router;
use crate::services::crates::{self as service, WORST_SECONDS_PER_TRACK};
use crate::services::player::{self, PlaybackState, Row};
use crate::services::{auth, discover_features};

const WAIT_KEY: &str = "discover.crate.wait-for-verdict";
const VERDICT_MENU: &str = "verdict";
const FIND_MENU: &str = "find";
const MORE_MENU: &str = "more";

#[component]
pub fn CratePage(genre: String, crate_id: String, tab: Option<String>) -> Element {
    notify::watch_crates();
    let (loaded, load_error) = use_discover_load();
    let mut renaming = use_signal(|| false);
    let mut confirm_delete = use_signal(|| false);
    let mut new_name = use_signal(String::new);
    {
        let (g, c, t) = (genre.clone(), crate_id.clone(), tab.clone());
        use_effect(use_reactive!(|g, c, t| {
            let _ = (g, c, t);
            renaming.set(false);
            confirm_delete.set(false);
        }));
    }
    let krate = service::get(&crate_id).filter(|c| c.genre == genre);
    browser::set_title(&format!(
        "{} · Discover {genre} · Cloud Booth",
        krate.as_ref().map_or("List", |c| c.name.as_str())
    ));

    let id = crate_id.clone();
    let mut save_name = move || {
        let name = new_name();
        if !name.trim().is_empty() {
            service::rename(&id, &name);
        }
        renaming.set(false);
    };

    let title = if renaming() && krate.is_some() {
        let mut save2 = save_name.clone();
        rsx! {
            input {
                class: "discover-input crate-rename",
                "data-rename-input": "",
                value: "{new_name}",
                oninput: move |e| new_name.set(e.value()),
                onkeydown: crate::platform::on_ui(move |e: KeyboardEvent| {
                    if e.key() == Key::Enter {
                        save2();
                    } else if e.key() == Key::Escape {
                        renaming.set(false);
                    }
                }),
            }
            button { class: "discover-button", "data-rename-save": "", onclick: crate::platform::on_ui(move |_| save_name()), "Save" }
            button { class: "discover-button subtle", onclick: move |_| renaming.set(false), "Cancel" }
        }
    } else {
        let name = krate.as_ref().map_or(crate_id.clone(), |c| c.name.clone());
        let current = name.clone();
        rsx! {
            span { class: "crate-name", "data-crate-name": "", "{name}" }
            if krate.is_some() {
                button { class: "discover-button subtle", "data-rename": "", title: "Rename",
                    onclick: move |_| {
                        new_name.set(current.clone());
                        renaming.set(true);
                    },
                    "✎"
                }
                button { class: "discover-button subtle", "data-delete-crate": "", title: "Delete this list",
                    onclick: move |_| confirm_delete.set(true),
                    "🗑"
                }
            }
        }
    };

    let confirm = match (&krate, confirm_delete()) {
        (Some(c), true) => {
            let (id, g) = (c.id.clone(), genre.clone());
            rsx! {
                div { class: "discover-report crate-confirm", role: "alertdialog", "data-confirm-delete": "",
                    p { "Delete “{c.name}” and its {c.items.len()} tracks? Verdicts you gave stay in the log, but the list is gone on every device." }
                    button { class: "discover-button", "data-confirm-delete-yes": "",
                        onclick: crate::platform::on_ui(move |_| {
                            service::delete(&id);
                            confirm_delete.set(false);
                            router::navigate(&format!("/discover/{g}"));
                        }),
                        "Delete"
                    }
                    button { class: "discover-button subtle", onclick: move |_| confirm_delete.set(false), "Keep it" }
                }
            }
        }
        _ => rsx! {},
    };

    let body = if !genres::is_genre(Some(&genre)) {
        rsx! { p { class: "state-message", "Unknown genre \"{genre}\". Discover has Z, H, P and C." } }
    } else if let Some(err) = load_error() {
        rsx! { p { class: "state-message error", role: "alert", "{err}" } }
    } else if !loaded() {
        rsx! { p { class: "state-message", "Loading the collection…" } }
    } else {
        let inner = match &krate {
            None => rsx! {
                p { class: "state-message", "data-crate-missing": "",
                    "There is no list “{crate_id}” in {genre}: it may have been deleted on another device. "
                    a { href: "discover/{genre}", "Back to {genre}" }
                }
            },
            Some(c) => {
                let queue = service::queue(c);
                let to_hear = c
                    .items
                    .iter()
                    .filter(|i| service::matches(i, CrateFilter::ToHear))
                    .count();
                let liked = service::liked(&c.id);
                let shortlist = service::shortlist(&c.id);
                let shortlist_tab = tab.as_deref() == Some("shortlist");
                let total = c.items.len();
                let short_n = liked.len() + shortlist.len();
                rsx! {
                    nav { class: "discover-tabs", role: "tablist",
                        a { role: "tab",
                            class: if shortlist_tab { "discover-tab " } else { "discover-tab active" },
                            aria_selected: if shortlist_tab { "false" } else { "true" },
                            href: "discover/{genre}/list/{crate_id}/tracks", "data-tab": "tracks",
                            title: "{to_hear} to hear, {queue.len()} of them playable, of {total}",
                            "Tracks "
                            span { class: "discover-count", "data-item-count": "{total}", "data-queue-count": "{queue.len()}", "{to_hear} to hear · {total}" }
                        }
                        a { role: "tab",
                            class: if shortlist_tab { "discover-tab active" } else { "discover-tab " },
                            aria_selected: if shortlist_tab { "true" } else { "false" },
                            href: "discover/{genre}/list/{crate_id}/shortlist", "data-tab": "shortlist",
                            "Shortlist "
                            span { class: "discover-count", "data-shortlist-count": "{short_n}", "{short_n}" }
                        }
                    }
                    if shortlist_tab {
                        CrateShortlistTab { krate: c.clone(), liked, shortlist }
                    } else {
                        CrateTracksTab { krate: c.clone() }
                    }
                }
            }
        };
        rsx! {
            CrateChips { genre: genre.clone(), active: Some(crate_id.clone()) }
            {inner}
        }
    };

    rsx! {
        div { class: "discover crate", "data-discover": "{genre}", "data-crate": "{crate_id}",
            header { class: "discover-header",
                div { class: "discover-heading",
                    h1 { class: "discover-title",
                        a { class: "crate-up", href: "discover/{genre}",
                            "Discover "
                            span { class: "discover-genre", "{genre}" }
                        }
                        " "
                        span { class: "crate-sep", "›" }
                        " "
                        {title}
                    }
                    if let Some(note) = krate.as_ref().and_then(|c| c.note.clone()) {
                        span { class: "discover-subtitle", "data-crate-note": "", "{note}" }
                    }
                }
                SaveStatusBlock {}
            }
            {confirm}
            {body}
        }
    }
}

fn store_of(url: &str) -> &'static str {
    let u = url.to_lowercase();
    if u.contains("soundcloud.com") {
        "SoundCloud"
    } else if u.contains("beatport.com") {
        "Beatport"
    } else {
        "Bandcamp"
    }
}

fn buy_text(url: &str) -> String {
    match store_of(url) {
        "SoundCloud" => "Open on SoundCloud ↗".to_owned(),
        store => format!("Buy on {store} ↗"),
    }
}

fn track_meta(t: &TrackState) -> String {
    [
        t.label.as_deref(),
        t.release_title.as_deref(),
        t.note.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter(|x| !x.trim().is_empty())
    .collect::<Vec<_>>()
    .join(" · ")
}

/// Pass 2 for a crate: liked and maybe tracks to rate and decide, then the buy list.
#[component]
fn CrateShortlistTab(krate: Crate, liked: Vec<TrackState>, shortlist: Vec<TrackState>) -> Element {
    let copied = use_signal(|| false);
    let copy_list = shortlist.clone();
    rsx! {
        section { class: "discover-section", "data-section": "to-decide",
            h2 { "Liked and maybe " span { class: "discover-count", "{liked.len()}" } }
            if liked.is_empty() {
                p { class: "discover-hint", "Tracks you like or mark \"maybe\" under Tracks wait here for a rating and a buy-or-skip." }
            } else {
                ul { class: "discover-list",
                    for t in liked.iter().cloned() {
                        {
                            let (k1, k2, k3) = (t.key.clone(), t.key.clone(), t.key.clone());
                            let link = t.track_url.clone().or_else(|| t.release_url.clone());
                            rsx! {
                                li { key: "{t.key}", class: "discover-row", "data-liked": "{t.key}",
                                    div { class: "discover-row-main",
                                        span { class: "discover-badge", if t.pass1 == Some(Pass1::Like) { "♥" } else { "?" } }
                                        span { class: "discover-row-title", "data-liked-title": "",
                                            "{t.artist.clone().unwrap_or_default()} – {t.title.clone().unwrap_or_default()}"
                                        }
                                        span { class: "discover-row-meta", "{track_meta(&t)}" }
                                    }
                                    div { class: "discover-row-actions",
                                        DiscoverStars { value: t.rating, on_rate: move |r: i32| service::judge_track(&k1, Some(r), None, None) }
                                        button { class: "discover-button buy", "data-buy": "", onclick: crate::platform::on_ui(move |_| service::judge_track(&k2, None, Some(Decision::Buy), None)), "Buy" }
                                        button { class: "discover-button", "data-dont-buy": "", onclick: crate::platform::on_ui(move |_| service::judge_track(&k3, None, Some(Decision::Skip), None)), "Don't buy" }
                                        if let Some(link) = link {
                                            a { class: "discover-link", href: "{link}", target: "_blank", rel: "noopener noreferrer", "{store_of(&link)} ↗" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        section { class: "discover-section", "data-section": "to-buy",
            h2 { "To buy " span { class: "discover-count", "{shortlist.len()}" } }
            if shortlist.is_empty() {
                p { class: "discover-hint", "Nothing to buy yet from “{krate.name}”." }
            } else {
                div { class: "discover-toolbar",
                    button { class: "discover-button", "data-copy-links": "",
                        onclick: crate::platform::on_ui(move |_| {
                            let text = service::shortlist_links(&copy_list);
                            spawn(async move {
                                let ok = service::copy_to_clipboard(&text).await;
                                set_safe(copied, ok);
                            });
                        }),
                        "Copy links"
                    }
                    if copied() {
                        span { class: "discover-hint", "data-copied": "", "Copied." }
                    }
                }
                ul { class: "discover-list",
                    for t in shortlist.iter().cloned() {
                        {
                            let (k1, k2) = (t.key.clone(), t.key.clone());
                            rsx! {
                                li { key: "{t.key}", class: "discover-row", "data-shortlisted": "{t.key}",
                                    div { class: "discover-row-main",
                                        span { class: "discover-stars-static", {"★".repeat(t.rating.unwrap_or(0).max(0) as usize)} }
                                        span { class: "discover-row-title",
                                            "{t.artist.clone().unwrap_or_default()} – {t.title.clone().unwrap_or_default()}"
                                        }
                                        span { class: "discover-row-meta", "{track_meta(&t)}" }
                                    }
                                    div { class: "discover-row-actions",
                                        if let Some(url) = t.release_url.clone() {
                                            a { class: "discover-link", href: "{url}", target: "_blank", rel: "noopener noreferrer", "data-buy-link": "",
                                                {buy_text(&url)}
                                            }
                                        }
                                        button { class: "discover-button", "data-bought": "", onclick: crate::platform::on_ui(move |_| service::judge_track(&k1, None, None, Some(true))), "Bought" }
                                        button { class: "discover-button", "data-remove": "", onclick: crate::platform::on_ui(move |_| service::judge_track(&k2, None, Some(Decision::Skip), None)), "Remove" }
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

/* ---------- the Tracks tab ---------- */

fn filter_id(f: CrateFilter) -> &'static str {
    match f {
        CrateFilter::ToHear => "tohear",
        CrateFilter::Skipped => "skipped",
        CrateFilter::Maybe => "maybe",
        CrateFilter::Liked => "liked",
        CrateFilter::ToBuy => "tobuy",
        CrateFilter::NotFound => "notfound",
        CrateFilter::All => "all",
    }
}

const FILTERS: [CrateFilter; 7] = [
    CrateFilter::ToHear,
    CrateFilter::Skipped,
    CrateFilter::Maybe,
    CrateFilter::Liked,
    CrateFilter::ToBuy,
    CrateFilter::NotFound,
    CrateFilter::All,
];

fn state_name(s: CrateItemState) -> &'static str {
    match s {
        CrateItemState::Pending => "pending",
        CrateItemState::Found => "found",
        CrateItemState::Ambiguous => "ambiguous",
        CrateItemState::NotFound => "notfound",
        CrateItemState::Owned => "owned",
    }
}

fn verdict_name(v: CrateVerdict) -> &'static str {
    match v {
        CrateVerdict::Unheard => "unheard",
        CrateVerdict::Skipped => "skipped",
        CrateVerdict::Maybe => "maybe",
        CrateVerdict::Liked => "liked",
        CrateVerdict::Rated => "rated",
        CrateVerdict::Buy => "buy",
        CrateVerdict::Bought => "bought",
    }
}

fn state_class(s: CrateItemState) -> &'static str {
    match s {
        CrateItemState::Found => "good",
        CrateItemState::NotFound => "bad",
        CrateItemState::Owned => "owned",
        _ => "",
    }
}

fn state_label(s: CrateItemState) -> &'static str {
    match s {
        CrateItemState::Ambiguous => "Pick one",
        CrateItemState::NotFound => "Not found yet",
        CrateItemState::Owned => "Already yours",
        _ => "Not looked up",
    }
}

fn store_name(source: Option<&str>) -> &'static str {
    match source {
        Some("soundcloud") => "SoundCloud",
        Some("beatport") => "Beatport",
        _ => "Bandcamp",
    }
}

fn item_meta(item: &CrateItem) -> String {
    [item.release.as_deref(), item.note.as_deref()]
        .into_iter()
        .flatten()
        .filter(|x| !x.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// A Bandcamp album page, the track not picked on it yet.
fn on_album_only(r: &CrateResolution) -> bool {
    r.source.as_deref() == Some("bandcamp")
        && r.track_id.is_none()
        && r.page_url
            .as_deref()
            .is_some_and(|u| u.to_lowercase().contains("/album/"))
}

fn found_text(item: &CrateItem, r: &CrateResolution) -> String {
    let release = if on_album_only(r) {
        Some(format!(
            "on album {}",
            r.release_title
                .clone()
                .unwrap_or_else(|| "(its page)".to_owned())
        ))
    } else {
        r.release_title.clone()
    };
    let mut bits: Vec<String> = [
        r.label.clone(),
        release,
        r.released.clone(),
        item.note.clone(),
    ]
    .into_iter()
    .flatten()
    .filter(|x| !x.trim().is_empty())
    .collect();
    if let Some(via) = r
        .via
        .as_deref()
        .filter(|v| *v == "pasted" || *v == "picked")
    {
        bits.push(via.to_owned());
    }
    if bits.is_empty() {
        String::new()
    } else {
        format!("· {}", bits.join(" · "))
    }
}

fn playable(i: &CrateItem) -> bool {
    service::state_of(i) == CrateItemState::Found
        && i.resolution.as_ref().and_then(|r| r.source.as_deref()) != Some("beatport")
}

fn is_bandcamp(i: &CrateItem) -> bool {
    i.resolution
        .as_ref()
        .is_some_and(|r| r.source.as_deref() == Some("bandcamp") && r.track_id.is_some())
}

struct TracksState {
    crate_id: String,
    filter: CrateFilter,
    add_text: String,
    add_result: Option<String>,
    pasted: HashMap<String, String>,
    open: Option<(String, &'static str)>,
    current_key: Option<String>,
    sticky_key: Option<String>,
    last_item: Option<String>,
    note: Option<String>,
    widget_key: Option<String>,
    widget_url: Option<String>,
    widget_attached: bool,
    widget_playing: bool,
    widget_error: Option<String>,
    widget_ref: Option<widget::Handle>,
    just_played_key: Option<String>,
    manual_key: Option<String>,
    wait_for_verdict: bool,
    offered: Option<String>,
    last_playing_key: Option<String>,
    entries: HashMap<String, Row>,
}

type St = Rc<RefCell<TracksState>>;

impl TracksState {
    fn is_open(&self, key: &str, kind: &str) -> bool {
        self.open
            .as_ref()
            .is_some_and(|(k, m)| k == key && *m == kind)
    }
}

/// The track on the card: the row Toni picked, else the first track to hear.
fn current_of(st: &St, c: &Crate) -> Option<CrateItem> {
    let (current_key, sticky, filter) = {
        let s = st.borrow();
        (s.current_key.clone(), s.sticky_key.clone(), s.filter)
    };
    if let Some(k) = &current_key
        && let Some(picked) = c.items.iter().find(|i| &i.key == k)
        && playable(picked)
        && (Some(&picked.key) == sticky.as_ref() || service::matches(picked, filter))
    {
        return Some(picked.clone());
    }
    c.items
        .iter()
        .find(|i| {
            playable(i)
                && service::verdict_of(i) == CrateVerdict::Unheard
                && service::matches(i, filter)
        })
        .cloned()
}

fn entry_for(st: &St, i: &CrateItem) -> Option<Row> {
    let r = i.resolution.as_ref()?;
    let id = format!("{}|{}", i.key, r.track_id.unwrap_or(0));
    if let Some(e) = st.borrow().entries.get(&id) {
        return Some(Rc::clone(e));
    }
    let stream = audio_url(
        r.track_id.unwrap_or(0),
        r.release_url
            .as_deref()
            .or(r.page_url.as_deref())
            .unwrap_or(""),
    );
    let title = r.title.clone().unwrap_or_else(|| i.title.clone());
    let artist = r.artist.clone().unwrap_or_else(|| i.artist.clone());
    let mut e = playable_item::discover(DiscoverPreview {
        track_key: &i.key,
        title: &title,
        artist: &artist,
        duration: r.duration.unwrap_or(0.0),
        stream_url: &stream,
        page_url: r.page_url.as_deref(),
        label: r.label.as_deref(),
        release_title: r.release_title.as_deref(),
    });
    if let Some(x) = e.external.as_mut() {
        x.source = "bandcamp".to_owned();
    }
    let row: Row = Rc::new(e);
    st.borrow_mut().entries.insert(id, Rc::clone(&row));
    Some(row)
}

/// The crate's Bandcamp tracks to hear are the player's queue. Waiting for a
/// verdict, the queue is the card's track alone, so continuous play and Next
/// stop there until it is judged.
fn offer_to_player(st: &St, crate_id: &str) {
    let Some(c) = service::get(crate_id) else {
        return;
    };
    let wait = st.borrow().wait_for_verdict;
    let list: Vec<CrateItem> = if wait {
        current_of(st, &c).filter(is_bandcamp).into_iter().collect()
    } else {
        service::queue(&c).into_iter().filter(is_bandcamp).collect()
    };
    let signature = format!(
        "{}|{}",
        if wait { "1" } else { "0" },
        list.iter()
            .map(|q| format!(
                "{}{}",
                q.key,
                q.resolution.as_ref().and_then(|r| r.track_id).unwrap_or(0)
            ))
            .collect::<Vec<_>>()
            .join(",")
    );
    if st.borrow().offered.as_deref() == Some(signature.as_str()) {
        return;
    }
    st.borrow_mut().offered = Some(signature);
    let rows: Vec<Row> = list.iter().filter_map(|i| entry_for(st, i)).collect();
    let id = format!("crate:{crate_id}");
    crate::platform::spawn(async move { player::offer_queue(&id, &rows) });
}

/// The player moved on by itself: the card follows, and the track it left
/// without a verdict is "Just played". A track Toni started himself clears it.
fn follow_player(st: &St, c: &Crate, playing: Option<String>) {
    let mut s = st.borrow_mut();
    if playing == s.last_playing_key {
        return;
    }
    let left = s.last_playing_key.take();
    s.last_playing_key = playing.clone();
    let Some(p) = c.items.iter().find(|q| Some(&q.key) == playing.as_ref()) else {
        return;
    };
    s.current_key = Some(p.key.clone());
    s.sticky_key = Some(p.key.clone());
    if s.manual_key.as_deref() == Some(p.key.as_str()) {
        s.just_played_key = None;
        s.manual_key = None;
        return;
    }
    if let Some(left) = left
        && let Some(before) = c.items.iter().find(|i| i.key == left)
        && service::verdict_of(before) == CrateVerdict::Unheard
    {
        s.just_played_key = Some(before.key.clone());
    }
}

fn next_after(c: &Crate, at: Option<&CrateItem>) -> Option<CrateItem> {
    let list: Vec<&CrateItem> = c
        .items
        .iter()
        .filter(|i| playable(i) && service::verdict_of(i) == CrateVerdict::Unheard)
        .collect();
    let index = |k: &str| c.items.iter().position(|i| i.key == k);
    let from = at.and_then(|a| index(&a.key));
    let not_at = |q: &&&CrateItem| at.is_none_or(|a| a.key != q.key);
    list.iter()
        .filter(not_at)
        .find(|q| index(&q.key) > from || from.is_none() && index(&q.key).is_some())
        .or_else(|| list.iter().find(not_at))
        .map(|q| (*q).clone())
}

fn stop_widget(st: &St) {
    let playing = {
        let s = st.borrow();
        s.widget_url.is_some() && s.widget_playing
    };
    if playing {
        widget_call("pause");
    }
    let mut s = st.borrow_mut();
    s.widget_playing = false;
    s.widget_key = None;
    s.widget_url = None;
}

/// Plays or pauses an item: the SoundCloud widget on the card, or the player bar.
async fn toggle_play(st: St, tick: Signal<u64>, key: String) {
    let Some(i) = service::item(&key) else {
        return;
    };
    let bump = move || {
        let mut t = tick;
        if let Ok(mut v) = t.try_write() {
            *v += 1;
        }
    };
    if i.resolution.as_ref().and_then(|r| r.source.as_deref()) == Some("soundcloud") {
        if !discover_features::sound_cloud() {
            return;
        }
        let (same, playing) = {
            let s = st.borrow();
            (
                s.widget_key.as_deref() == Some(key.as_str()) && s.widget_url.is_some(),
                s.widget_playing,
            )
        };
        if same {
            widget_call(if playing { "pause" } else { "play" });
            return;
        }
        if is_playing_state(player::state()) {
            player::pause();
        }
        let page = i
            .resolution
            .as_ref()
            .and_then(|r| r.page_url.clone())
            .unwrap_or_default();
        {
            let mut s = st.borrow_mut();
            s.widget_key = Some(key.clone());
            s.widget_url = Some(core_crates::soundcloud_widget_url(&page));
            s.widget_error = None;
            s.widget_playing = false;
            s.widget_attached = false;
        }
        bump();
        return;
    }
    // A Bandcamp link known without its track (a shipped research result): read its page first.
    if core_crates::needs_reading(&i) && !service::complete(&key).await {
        return;
    }
    let Some(i) = service::item(&key) else {
        return;
    };
    if !is_bandcamp(&i) {
        return;
    }
    stop_widget(&st);
    st.borrow_mut().manual_key = Some(key.clone());
    if auth::get_token().await.filter(|t| !t.is_empty()).is_none() {
        let route = router::current();
        auth::handle_expired(Some(&route)).await;
        return;
    }
    let crate_id = st.borrow().crate_id.clone();
    offer_to_player(&st, &crate_id);
    if let Some(row) = entry_for(&st, &i) {
        player::toggle(row).await;
    }
    bump();
}

/// Moves the card; plays the new one when asked.
fn move_to(st: &St, tick: Signal<u64>, to: Option<CrateItem>, play: bool) {
    {
        let mut s = st.borrow_mut();
        s.current_key = to.as_ref().map(|t| t.key.clone());
        s.sticky_key = s.current_key.clone();
        s.note = None;
    }
    let Some(to) = to else {
        stop_widget(st);
        return;
    };
    if play {
        let st = Rc::clone(st);
        crate::platform::spawn(toggle_play(st, tick, to.key));
    } else if st
        .borrow()
        .widget_key
        .as_ref()
        .is_some_and(|k| *k != to.key)
    {
        stop_widget(st);
    }
}

/// A crate's tracks in one list: each row shows its verdict as a badge, which
/// is also where the verdict is changed or undone. Chips filter it, "To hear"
/// by default. The row on the card opens inline with the player, Skip / Maybe
/// / Like, stars, Buy and a note; keys S M L B N O U P 1–5.
#[component]
fn CrateTracksTab(krate: Crate) -> Element {
    notify::watch_crates();
    let player_key = use_player_key();
    let mut tick = use_signal(|| 0_u64);
    let st: St = use_hook(|| {
        Rc::new(RefCell::new(TracksState {
            crate_id: String::new(),
            filter: CrateFilter::ToHear,
            add_text: String::new(),
            add_result: None,
            pasted: HashMap::new(),
            open: None,
            current_key: None,
            sticky_key: None,
            last_item: None,
            note: None,
            widget_key: None,
            widget_url: None,
            widget_attached: true,
            widget_playing: false,
            widget_error: None,
            widget_ref: None,
            just_played_key: None,
            manual_key: None,
            wait_for_verdict: browser::local_get(WAIT_KEY).as_deref() != Some("0"),
            offered: None,
            last_playing_key: None,
            entries: HashMap::new(),
        }))
    });
    {
        let st = Rc::clone(&st);
        use_drop(move || {
            let id = st.borrow().crate_id.clone();
            player::withdraw_offer(&format!("crate:{id}"));
            st.borrow_mut().widget_ref = None;
        });
    }
    let _ = tick();
    let (file_id, pstate) = player_key();
    let playing_now = playing_key(file_id.as_deref());
    let c = krate;

    // OnParametersSet: another crate opens on "To hear".
    {
        let mut s = st.borrow_mut();
        if s.crate_id != c.id {
            if !s.crate_id.is_empty() {
                player::withdraw_offer(&format!("crate:{}", s.crate_id));
            }
            s.crate_id = c.id.clone();
            s.filter = CrateFilter::ToHear;
            s.current_key = None;
            s.sticky_key = None;
            s.offered = None;
        }
    }
    follow_player(&st, &c, playing_now.clone());
    // The bar started playing something: the widget gives way.
    if pstate == PlaybackState::Playing && st.borrow().widget_playing {
        let st2 = Rc::clone(&st);
        spawn(async move { stop_widget(&st2) });
    }
    offer_to_player(&st, &c.id);

    // The SoundCloud widget: attach once its iframe is on the page.
    let needs_attach = {
        let s = st.borrow();
        !s.widget_attached && s.widget_url.is_some()
    };
    if needs_attach {
        st.borrow_mut().widget_attached = true;
        let st2 = Rc::clone(&st);
        spawn(async move { attach_widget(st2, tick).await });
    }

    let all: Vec<(CrateItem, CrateItemState, CrateVerdict)> = c
        .items
        .iter()
        .map(|i| (i.clone(), service::state_of(i), service::verdict_of(i)))
        .collect();
    let count = |f: CrateFilter| {
        all.iter()
            .filter(|(_, s, v)| core_crates::filter_matches(f, *s, *v))
            .count()
    };
    let pending = all
        .iter()
        .filter(|(_, s, _)| *s == CrateItemState::Pending)
        .count();
    let run = service::run().filter(|r| r.crate_id == c.id);
    let running = run.as_ref().is_some_and(|r| r.running);
    let cur = current_of(&st, &c);
    let filter = st.borrow().filter;
    let sticky = st.borrow().sticky_key.clone();
    let wait = st.borrow().wait_for_verdict;
    let just_played = st
        .borrow()
        .just_played_key
        .clone()
        .and_then(|k| c.items.iter().find(|i| i.key == k).cloned())
        .filter(|i| service::verdict_of(i) == CrateVerdict::Unheard);
    let is_playing = is_playing_state(pstate);
    let anything_playing = st.borrow().widget_playing
        || (playing_now
            .as_deref()
            .is_some_and(|k| k.starts_with(&format!("{}{}:", core_crates::KEY_PREFIX, c.id)))
            && is_playing);

    let bump = move || tick += 1;

    // A verdict on the card moves it on; waiting for a verdict, the verdict starts the next one.
    let verdict = {
        let st = Rc::clone(&st);
        let id = c.id.clone();
        let playing_now = playing_now.clone();
        move |v: Pass1| {
            let Some(c) = service::get(&id) else { return };
            let Some(item) = current_of(&st, &c) else {
                return;
            };
            let playing = anything_playing
                || (st.borrow().wait_for_verdict
                    && playing_now.as_deref() == Some(item.key.as_str()));
            let next = next_after(&c, Some(&item));
            service::judge(&item, Some(v), None, None, None, None);
            st.borrow_mut().last_item = Some(item.key.clone());
            move_to(&st, tick, next, playing);
            let mut b = bump;
            b();
        }
    };
    let rate = {
        let st = Rc::clone(&st);
        let id = c.id.clone();
        move |stars: i32| {
            let Some(c) = service::get(&id) else { return };
            let Some(item) = current_of(&st, &c) else {
                return;
            };
            {
                let mut s = st.borrow_mut();
                s.sticky_key = Some(item.key.clone());
                s.current_key = Some(item.key.clone());
                s.last_item = Some(item.key.clone());
            }
            service::judge(&item, None, Some(stars), None, None, None);
            let mut b = bump;
            b();
        }
    };
    let toggle_buy = |item: &CrateItem| {
        let already = service::track_of(item).and_then(|t| t.decision) == Some(Decision::Buy);
        service::judge(
            item,
            Some(Pass1::Like),
            None,
            Some(if already {
                Decision::Skip
            } else {
                Decision::Buy
            }),
            None,
            None,
        );
    };
    let buy = {
        let st = Rc::clone(&st);
        let id = c.id.clone();
        move || {
            let Some(c) = service::get(&id) else { return };
            let Some(item) = current_of(&st, &c) else {
                return;
            };
            {
                let mut s = st.borrow_mut();
                s.sticky_key = Some(item.key.clone());
                s.current_key = Some(item.key.clone());
                s.last_item = Some(item.key.clone());
            }
            toggle_buy(&item);
            let mut b = bump;
            b();
        }
    };
    let set_note = {
        let st = Rc::clone(&st);
        let id = c.id.clone();
        move |text: String| {
            let Some(c) = service::get(&id) else { return };
            let Some(item) = current_of(&st, &c) else {
                return;
            };
            {
                let mut s = st.borrow_mut();
                s.sticky_key = Some(item.key.clone());
                s.current_key = Some(item.key.clone());
                s.note = Some(text.clone());
                s.last_item = Some(item.key.clone());
            }
            service::judge(&item, None, None, None, Some(text), None);
            let mut b = bump;
            b();
        }
    };
    let undo = {
        let st = Rc::clone(&st);
        move || {
            let Some(last) = st.borrow_mut().last_item.take() else {
                return;
            };
            service::clear_verdict(&last);
            move_to(&st, tick, service::item(&last), false);
            let mut b = bump;
            b();
        }
    };
    let play = {
        let st = Rc::clone(&st);
        move |key: String| {
            let st = Rc::clone(&st);
            crate::platform::spawn(toggle_play(st, tick, key));
        }
    };

    let on_key = {
        let (verdict, rate, buy, undo, play) = (
            verdict.clone(),
            rate.clone(),
            buy.clone(),
            undo.clone(),
            play.clone(),
        );
        let st = Rc::clone(&st);
        let id = c.id.clone();
        move |e: KeyboardEvent| {
            let m = e.modifiers();
            if m.ctrl() || m.meta() || m.alt() {
                return;
            }
            let current = service::get(&id).and_then(|c| current_of(&st, &c));
            match e.key() {
                Key::Escape => {
                    st.borrow_mut().open = None;
                    let mut b = bump;
                    b();
                }
                Key::Character(k) => match k.as_str() {
                    "s" | "x" => verdict(Pass1::Skip),
                    "m" => verdict(Pass1::Maybe),
                    "l" | "+" => verdict(Pass1::Like),
                    "b" => buy(),
                    "u" => undo(),
                    "n" if current.is_some() => {
                        e.prevent_default();
                        spawn(async {
                            browser::sleep(Duration::ZERO).await;
                            browser::focus_selector("[data-crate-tracks] [data-note]");
                        });
                    }
                    "o" => {
                        if let Some(url) =
                            current.and_then(|c| c.resolution.and_then(|r| r.page_url))
                        {
                            open_tab(&url);
                        }
                    }
                    "1" | "2" | "3" | "4" | "5" => rate(k.parse().unwrap_or(0)),
                    "p" => {
                        if let Some(c) = current {
                            play(c.key);
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    };

    let visible: Vec<(CrateItem, CrateItemState, CrateVerdict)> = all
        .iter()
        .filter(|(i, s, v)| {
            core_crates::filter_matches(filter, *s, *v) || Some(&i.key) == sticky.as_ref()
        })
        .cloned()
        .collect();
    let empty_text = match filter {
        CrateFilter::ToHear if pending > 0 => format!(
            "Nothing found to hear yet: {pending} tracks not looked up. Use Find all, or Find ▾ on a track under Not found."
        ),
        CrateFilter::ToHear => {
            "Every track has a verdict. Rate the keepers under Liked, then buy them under To buy."
                .to_owned()
        }
        f => format!("Nothing under {}.", core_crates::filter_label(f)),
    };

    let report = run.as_ref().map(|r| {
        let lines: Vec<ReportLine> = r
            .results
            .iter()
            .map(|o| ReportLine {
                name: o.name.clone(),
                kind: o.kind.to_owned(),
                text: o.text.clone(),
                css: match o.kind {
                    "found" => "good",
                    "error" => "bad",
                    _ => "",
                },
            })
            .collect();
        let track_no = (r.done + 1).min(r.total);
        let left = duration(((r.total - r.done.min(r.total)) * WORST_SECONDS_PER_TRACK) as f64);
        let s = if r.lookups == 1 { "" } else { "s" };
        let meter = rsx! {
            "Find all · track {track_no} of {r.total} · "
            span { "data-request-count": "", "{r.lookups}" }
            " lookup{s} so far · up to about {left} left"
        };
        rsx! {
            RunReport {
                running: r.running,
                now: format!("Finding {}… {}", r.current.clone().unwrap_or_default(), r.detail.clone().unwrap_or_default()),
                meter,
                done: Some(r.message.clone().unwrap_or_default()),
                results: lines,
            }
        }
    });

    let id_for_find = c.id.clone();
    let st_wait = Rc::clone(&st);
    let st_jp = Rc::clone(&st);
    let st_jp2 = Rc::clone(&st);
    let jp_view = just_played.map(|jp| {
        let make = |v: Pass1| {
            let st = Rc::clone(&st_jp);
            let jp = jp.clone();
            move |_| {
                service::judge(&jp, Some(v), None, None, None, None);
                st.borrow_mut().just_played_key = None;
                let mut b = bump;
                b();
            }
        };
        let st_d = Rc::clone(&st_jp2);
        rsx! {
            div { class: "crate-just-played", role: "status", "data-just-played": "{jp.key}",
                span { "Just played: " strong { "{jp.artist} – {jp.title}" } }
                span { class: "crate-just-played-verdicts",
                    button { class: "discover-verdict skip", "data-just-played-verdict": "skip", onclick: crate::platform::on_ui(make(Pass1::Skip)), "✗ Skip" }
                    button { class: "discover-verdict maybe", "data-just-played-verdict": "maybe", onclick: crate::platform::on_ui(make(Pass1::Maybe)), "? Maybe" }
                    button { class: "discover-verdict like", "data-just-played-verdict": "like", onclick: crate::platform::on_ui(make(Pass1::Like)), "♥ Like" }
                    button { class: "discover-button subtle", "data-just-played-dismiss": "", title: "Leave it unheard",
                        onclick: crate::platform::on_ui(move |_| {
                            st_d.borrow_mut().just_played_key = None;
                            let mut b = bump;
                            b();
                        }),
                        "✕"
                    }
                }
            }
        }
    });

    let rows = visible.iter().map(|(item, state, verdict_v)| {
        let p = service::progress_of(&item.key);
        let res = item.resolution.clone();
        let track = service::track_of(item);
        let is_current = cur.as_ref().is_some_and(|x| x.key == item.key);
        let key = item.key.clone();
        let data_state = if p.busy { "busy" } else { state_name(*state) };
        let vname = verdict_name(*verdict_v);
        let (verdict_open, find_open, more_open) = {
            let s = st.borrow();
            (s.is_open(&key, VERDICT_MENU), s.is_open(&key, FIND_MENU), s.is_open(&key, MORE_MENU))
        };
        let toggle_menu = |kind: &'static str| {
            let st = Rc::clone(&st);
            let key = key.clone();
            move |_| {
                let open = st.borrow().is_open(&key, kind);
                st.borrow_mut().open = if open { None } else { Some((key.clone(), kind)) };
                let mut b = bump;
                b();
            }
        };
        let close_then = |f: Rc<dyn Fn()>| {
            let st = Rc::clone(&st);
            move |_| {
                st.borrow_mut().open = None;
                f();
                let mut b = bump;
                b();
            }
        };
        let source = res.as_ref().and_then(|r| r.source.clone());
        let source_attr = source.clone().unwrap_or_default();
        let class = format!(
            "discover-row crate-item {}{}",
            state_class(*state),
            if is_current { " current" } else { "" }
        );
        let pasted_value = st.borrow().pasted.get(&key).cloned().unwrap_or_default();
        let paste_box = {
            let (st1, st2, st3) = (Rc::clone(&st), Rc::clone(&st), Rc::clone(&st));
            let (k1, k2, k3) = (key.clone(), key.clone(), key.clone());
            let use_url = move |st: St, k: String| {
                let url = st.borrow().pasted.get(&k).cloned().unwrap_or_default();
                let k2 = k.clone();
                service::paste(&k, &url, move || {
                    let ok = service::progress_of(&k2).error.is_none()
                        && service::item(&k2).is_some_and(|i| {
                            matches!(service::state_of(&i), CrateItemState::Found | CrateItemState::Ambiguous)
                        });
                    if ok {
                        let mut s = st.borrow_mut();
                        s.pasted.remove(&k2);
                        s.open = None;
                    }
                    let mut t = tick;
                    if let Ok(mut v) = t.try_write() {
                        *v += 1;
                    }
                });
            };
            let use_url2 = use_url;
            rsx! {
                span { class: "crate-paste",
                    input {
                        class: "discover-input",
                        "data-paste-url": "",
                        placeholder: service::paste_hint(),
                        value: "{pasted_value}",
                        oninput: move |e| {
                            st1.borrow_mut().pasted.insert(k1.clone(), e.value());
                        },
                        onkeydown: move |e: KeyboardEvent| {
                            e.stop_propagation();
                            if e.key() == Key::Enter {
                                let (st, key) = (Rc::clone(&st2), k2.clone());
                                crate::platform::ui(move || use_url(st, key));
                            }
                        },
                    }
                    button { class: "discover-button", "data-use-url": "", disabled: p.busy,
                        onclick: crate::platform::on_ui(move |_| use_url2(Rc::clone(&st3), k3.clone())),
                        "Use"
                    }
                }
            }
        };
        let find_again = {
            let k = key.clone();
            close_then(Rc::new(move || service::find_again(&k)))
        };
        let find_again2 = {
            let k = key.clone();
            close_then(Rc::new(move || service::find_again(&k)))
        };
        let remove = {
            let k = key.clone();
            close_then(Rc::new(move || {
                if let Some(i) = service::item(&k) {
                    service::remove_item(&i);
                }
            }))
        };
        let set_verdict = |v: Pass1| {
            let st = Rc::clone(&st);
            let item = item.clone();
            move |_| {
                service::judge(&item, Some(v), None, None, None, None);
                let mut s = st.borrow_mut();
                if s.just_played_key.as_deref() == Some(item.key.as_str()) {
                    s.just_played_key = None;
                }
                s.open = None;
                drop(s);
                let mut b = bump;
                b();
            }
        };
        let item_buy = {
            let item = item.clone();
            move |_| toggle_buy(&item)
        };
        let item_bought = {
            let item = item.clone();
            let bought = track.as_ref().is_some_and(|t| t.bought);
            move |_| service::judge(&item, None, None, None, None, Some(!bought))
        };
        let item_rate = {
            let item = item.clone();
            move |s: i32| service::judge(&item, None, Some(s), None, None, None)
        };
        let clear = {
            let k = key.clone();
            close_then(Rc::new(move || service::clear_verdict(&k)))
        };
        let find_it = {
            let st = Rc::clone(&st);
            let k = key.clone();
            move |_| {
                let st = Rc::clone(&st);
                let k2 = k.clone();
                service::find(&k, move || {
                    if service::item(&k2).is_some_and(|i| service::state_of(&i) != CrateItemState::Pending) {
                        st.borrow_mut().open = None;
                    }
                    let mut t = tick;
                    if let Ok(mut v) = t.try_write() {
                        *v += 1;
                    }
                });
            }
        };
        let try_sc = {
            let k = key.clone();
            move |_| service::try_sound_cloud(&k)
        };
        let listen = {
            let st = Rc::clone(&st);
            let play = play.clone();
            let k = key.clone();
            move |_| {
                st.borrow_mut().open = None;
                {
                    let mut s = st.borrow_mut();
                    s.current_key = Some(k.clone());
                    s.sticky_key = Some(k.clone());
                    s.note = None;
                }
                play(k.clone());
            }
        };
        let track_rating = track.as_ref().and_then(|t| t.rating);
        let pass1 = track.as_ref().and_then(|t| t.pass1);
        let decision = track.as_ref().and_then(|t| t.decision);
        let bought = track.as_ref().is_some_and(|t| t.bought);
        let card = if is_current && res.is_some() {
            let r = res.clone().unwrap_or_default();
            let (widget_key, widget_url, widget_playing, widget_error, last_item, note) = {
                let s = st.borrow();
                (s.widget_key.clone(), s.widget_url.clone(), s.widget_playing, s.widget_error.clone(), s.last_item.clone(), s.note.clone())
            };
            let here = playing_now.as_deref() == Some(key.as_str()) && is_playing;
            let widget_here = widget_key.as_deref() == Some(key.as_str()) && widget_playing;
            let note_value = track.as_ref().and_then(|t| t.note.clone()).or(note).unwrap_or_default();
            let (v1, v2, v3) = (verdict.clone(), verdict.clone(), verdict.clone());
            let (buy1, note1, undo1) = (buy.clone(), set_note.clone(), undo.clone());
            let (play1, play2) = (play.clone(), play.clone());
            let (k1, k2) = (key.clone(), key.clone());
            let show_widget = widget_key.as_deref() == Some(key.as_str()) && widget_url.is_some();
            let sc = r.source.as_deref() == Some("soundcloud");
            rsx! {
                article { class: "discover-card crate-card", "data-current": "{key}",
                    div { class: "discover-card-track",
                        span { class: "discover-track-title", "data-track-title": "", "{item.title}" }
                        span { class: "discover-track-artist", "{item.artist}" }
                        span { class: "discover-track-length", "{length(r.duration.unwrap_or(0.0))}" }
                    }
                    div { class: "discover-play",
                        if sc {
                            button {
                                class: if widget_here { "discover-button discover-play-button on" } else { "discover-button discover-play-button " },
                                "data-play-preview": "", "data-play-source": "soundcloud", title: "Play or pause (P)",
                                onclick: crate::platform::on_ui(move |_| play1(k1.clone())),
                                if widget_here { "❚❚ Pause" } else { "▶ Play" }
                            }
                            span { class: "discover-hint", "data-widget-note": "", "SoundCloud widget: plays here, not in the player bar; no gapless, no waveform" }
                        } else {
                            button {
                                class: if here { "discover-button discover-play-button on" } else { "discover-button discover-play-button " },
                                "data-play-preview": "", "data-play-source": "bandcamp", title: "Play or pause (P)", disabled: p.busy,
                                onclick: crate::platform::on_ui(move |_| play2(k2.clone())),
                                if here { "❚❚ Pause" } else { "▶ Play" }
                            }
                            span { class: "discover-hint", "Bandcamp stream · plays in the player bar" }
                        }
                    }
                    if show_widget {
                        iframe {
                            key: "{key}",
                            class: "crate-widget",
                            "data-soundcloud-widget": "",
                            title: "SoundCloud player",
                            src: widget_url.clone().unwrap_or_default(),
                            allow: "autoplay",
                            "scrolling": "no",
                            "frameborder": "no",
                        }
                    }
                    if let Some(err) = widget_error {
                        p { class: "discover-warn", "data-widget-error": "", "{err}" }
                    }
                    div { class: "discover-verdicts",
                        button { class: "discover-verdict skip", "data-verdict": "skip", title: "Skip (S): heard, not for me", onclick: crate::platform::on_ui(move |_| v1(Pass1::Skip)), "✗ Skip" }
                        button { class: "discover-verdict maybe", "data-verdict": "maybe", title: "Maybe (M)", onclick: crate::platform::on_ui(move |_| v2(Pass1::Maybe)), "? Maybe" }
                        button { class: "discover-verdict like", "data-verdict": "like", title: "Like (L)", onclick: crate::platform::on_ui(move |_| v3(Pass1::Like)), "♥ Like" }
                    }
                    div { class: "discover-card-extra",
                        DiscoverStars { value: track_rating, on_rate: rate.clone() }
                        button { class: if decision == Some(Decision::Buy) { "discover-button buy on" } else { "discover-button buy " },
                            "data-buy": "", title: "Buy (B)", onclick: crate::platform::on_ui(move |_| buy1()), "Buy"
                        }
                        input {
                            class: "discover-input discover-note",
                            "data-note": "",
                            placeholder: "Note (N)",
                            value: "{note_value}",
                            onchange: crate::platform::on_ui(move |e: Event<FormData>| note1(e.value())),
                            onkeydown: move |e| e.stop_propagation(),
                        }
                        if last_item.is_some() {
                            button { class: "discover-button", "data-undo": "", title: "Undo (U)", onclick: crate::platform::on_ui(move |_| undo1()), "Undo" }
                        }
                    }
                }
            }
        } else {
            rsx! {}
        };
        let sound_cloud = discover_features::sound_cloud();
        let busy_or_run = p.busy || running;
        let item_title_hint = item.uploader.as_ref().map(|u| format!("Uploaded by {u}"));
        rsx! {
            li {
                key: "{key}",
                class: "{class}",
                "data-crate-item": "{key}",
                "data-state": data_state,
                "data-verdict-state": vname,
                div { class: "crate-row-line",
                    button {
                        r#type: "button",
                        class: "crate-badge verdict-{vname}",
                        "data-verdict-badge": vname,
                        title: "{core_crates::explain(*verdict_v)}: click to change or undo",
                        aria_expanded: if verdict_open { "true" } else { "false" },
                        onclick: crate::platform::on_ui(toggle_menu(VERDICT_MENU)),
                        "{core_crates::badge(*verdict_v, track_rating)}"
                    }
                    div { class: "discover-row-main",
                        span { class: "discover-row-title", "data-item-title": "", title: item_title_hint, "{item.artist} – {item.title}" }
                        span { class: "discover-row-meta", "data-item-meta": "",
                            if *state == CrateItemState::Found && res.is_some() {
                                {
                                    let r = res.clone().unwrap_or_default();
                                    let unsure = (r.via.as_deref() == Some("research")).then(|| r.message.clone()).flatten();
                                    let bp = r.beatport_url.clone().filter(|_| r.source.as_deref() != Some("beatport"));
                                    rsx! {
                                        a { class: "crate-store store-{source_attr}", "data-source-link": "", "data-source": "{source_attr}",
                                            href: r.page_url.clone().unwrap_or_default(), target: "_blank", rel: "noopener noreferrer",
                                            title: "Open on {store_name(source.as_deref())}",
                                            "{store_name(source.as_deref())} ↗"
                                        }
                                        if let Some(bp) = bp {
                                            " "
                                            a { class: "crate-store store-beatport", "data-beatport-link": "", href: "{bp}", target: "_blank", rel: "noopener noreferrer", "Beatport ↗" }
                                        }
                                        if r.free == Some(true) {
                                            " "
                                            span { class: "crate-free", "data-free": "", title: "Free or name-your-price", "free" }
                                        }
                                        " "
                                        span { "data-found": "", "{found_text(item, &r)}" }
                                        if let Some(unsure) = unsure {
                                            " "
                                            span { class: "crate-unsure", "data-unverified": "", title: "{unsure}", "· unverified" }
                                        }
                                    }
                                }
                            } else {
                                span { class: "crate-state", "data-state-label": "",
                                    title: if *state == CrateItemState::NotFound { res.as_ref().and_then(|r| r.message.clone()) } else { None },
                                    "{state_label(*state)}"
                                }
                                if !item_meta(item).is_empty() {
                                    span { "data-item-note": "", " · {item_meta(item)}" }
                                }
                            }
                            if let Some(link) = item.link.clone() {
                                " "
                                a { class: "discover-link", "data-item-link": "", href: "{link}", target: "_blank", rel: "noopener noreferrer", "↗" }
                            }
                        }
                        if *state == CrateItemState::Ambiguous && res.as_ref().and_then(|r| r.candidates.as_ref()).is_some_and(|c| !c.is_empty()) {
                            span { class: "discover-row-meta", "data-item-message": "", "{res.as_ref().and_then(|r| r.message.clone()).unwrap_or_default()}" }
                            ul { class: "crate-candidates", "data-candidates": "",
                                for (ci, cand) in res.as_ref().and_then(|r| r.candidates.clone()).unwrap_or_default().into_iter().enumerate() {
                                    {
                                        let pick_id = cand.discogs_id.or(cand.track_id).map(|x| x.to_string()).unwrap_or_default();
                                        let k = key.clone();
                                        let c2 = cand.clone();
                                        let meta = [cand.label.clone(), cand.year.clone()].into_iter().flatten().filter(|x| !x.trim().is_empty()).collect::<Vec<_>>().join(", ");
                                        let who = cand.artist.clone().map_or(String::new(), |a| format!("{a} – "));
                                        let bc = (cand.kind == "bandcamp").then(|| cand.url.clone()).flatten();
                                        rsx! {
                                            li { key: "{ci}",
                                                button { class: "discover-button", "data-pick": "{pick_id}", disabled: p.busy,
                                                    onclick: crate::platform::on_ui(move |_| service::pick(&k, c2.clone())),
                                                    "Use"
                                                }
                                                " {who}{cand.title} "
                                                span { class: "discover-row-meta", "{meta}" }
                                                if let Some(cu) = bc {
                                                    " "
                                                    a { class: "discover-link", href: "{cu}", target: "_blank", rel: "noopener noreferrer", "Bandcamp ↗" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if p.busy {
                            span { class: "discover-hint", "data-item-progress": "", "{p.message.clone().unwrap_or_default()}" }
                        }
                        if let Some(err) = p.error.clone() {
                            span { class: "discover-warn", "data-item-error": "", "{err}" }
                        }
                    }
                    div { class: "discover-row-actions crate-actions",
                        if *state == CrateItemState::Found && source.as_deref() == Some("beatport") {
                            a { class: "discover-button", "data-listen-beatport": "", href: res.as_ref().and_then(|r| r.page_url.clone()).unwrap_or_default(),
                                target: "_blank", rel: "noopener noreferrer", title: "Beatport's previews need its API: hear it on Beatport",
                                "Listen on Beatport ↗"
                            }
                        } else if *state == CrateItemState::Found && !is_current {
                            button { class: "discover-button", "data-listen-button": "", disabled: p.busy, onclick: crate::platform::on_ui(listen), "▶ Listen" }
                        } else if matches!(state, CrateItemState::Pending | CrateItemState::NotFound | CrateItemState::Ambiguous) {
                            button { class: "discover-button", "data-find-menu-toggle": "", aria_expanded: if find_open { "true" } else { "false" },
                                disabled: p.busy, onclick: crate::platform::on_ui(toggle_menu(FIND_MENU)), "Find ▾"
                            }
                        }
                        button { class: "discover-button subtle", "data-more": "", title: "More", aria_expanded: if more_open { "true" } else { "false" },
                            onclick: crate::platform::on_ui(toggle_menu(MORE_MENU)), "⋯"
                        }
                    }
                }
                if verdict_open {
                    div { class: "crate-menu crate-verdict-menu", "data-verdict-menu": "",
                        button { class: if pass1 == Some(Pass1::Skip) { "discover-verdict skip on" } else { "discover-verdict skip " }, "data-set-verdict": "skip", onclick: crate::platform::on_ui(set_verdict(Pass1::Skip)), "✗ Skip" }
                        button { class: if pass1 == Some(Pass1::Maybe) { "discover-verdict maybe on" } else { "discover-verdict maybe " }, "data-set-verdict": "maybe", onclick: crate::platform::on_ui(set_verdict(Pass1::Maybe)), "? Maybe" }
                        button { class: if pass1 == Some(Pass1::Like) { "discover-verdict like on" } else { "discover-verdict like " }, "data-set-verdict": "like", onclick: crate::platform::on_ui(set_verdict(Pass1::Like)), "♥ Like" }
                        DiscoverStars { value: track_rating, on_rate: item_rate }
                        button { class: if decision == Some(Decision::Buy) { "discover-button buy on" } else { "discover-button buy " }, "data-set-verdict": "buy", onclick: crate::platform::on_ui(item_buy), "🛒 Buy" }
                        button { class: if bought { "discover-button on" } else { "discover-button " }, "data-set-verdict": "bought", onclick: crate::platform::on_ui(item_bought), "✓ Bought" }
                        if *verdict_v != CrateVerdict::Unheard {
                            button { class: "discover-button subtle", "data-verdict-clear": "", title: "Back to unheard", onclick: crate::platform::on_ui(clear), "Undo: unheard" }
                        }
                    }
                }
                if find_open {
                    div { class: "crate-menu crate-find-menu", "data-find-menu": "",
                        if *state == CrateItemState::Pending {
                            button { class: "discover-button", "data-find": "", disabled: busy_or_run, title: "Look for its Bandcamp page", onclick: crate::platform::on_ui(find_it), "Find it for me" }
                        } else {
                            button { class: "discover-button subtle", "data-find-again": "", disabled: p.busy, title: "Look it up again", onclick: crate::platform::on_ui(find_again), "Find again" }
                        }
                        a { class: "discover-link", "data-bandcamp-search": "", href: core_crates::bandcamp_search_url(item), target: "_blank", rel: "noopener noreferrer",
                            title: "Bandcamp's own search, in a new tab", "Find on Bandcamp ↗"
                        }
                        a { class: "discover-link", "data-beatport-search": "", href: core_crates::beatport_search_url(item), target: "_blank", rel: "noopener noreferrer",
                            title: "Beatport's own search, in a new tab", "Find on Beatport ↗"
                        }
                        if sound_cloud {
                            a { class: "discover-link", "data-soundcloud-search": "", href: core_crates::soundcloud_search_url(item), target: "_blank", rel: "noopener noreferrer",
                                title: "SoundCloud's own search, in a new tab", "Find on SoundCloud ↗"
                            }
                            button { class: "discover-button", "data-try-soundcloud": "", disabled: p.busy, onclick: crate::platform::on_ui(try_sc),
                                title: "Ask SoundCloud's oEmbed for the uploader's or the artist's track with this title", "Try SoundCloud"
                            }
                        }
                        {paste_box.clone()}
                    }
                }
                if more_open {
                    div { class: "crate-menu crate-more-menu", "data-more-menu": "",
                        if *state != CrateItemState::Owned && *state != CrateItemState::Pending {
                            button { class: "discover-button subtle", "data-find-again": "", disabled: p.busy, title: "Forget this result and look it up again", onclick: crate::platform::on_ui(find_again2), "Find again" }
                        }
                        if *state == CrateItemState::Found {
                            {paste_box}
                        }
                        button { class: "discover-button subtle", "data-remove-item": "", title: "Remove from this list", onclick: crate::platform::on_ui(remove), "Remove from list" }
                    }
                }
                {card}
            }
        }
    }).collect::<Vec<_>>();

    let (add_text, add_result) = {
        let s = st.borrow();
        (s.add_text.clone(), s.add_result.clone())
    };
    let st_add = Rc::clone(&st);
    let st_add2 = Rc::clone(&st);
    let add_id = c.id.clone();
    let find_all_text = if running {
        "Finding…".to_owned()
    } else {
        format!("Find all ({pending})")
    };

    rsx! {
        section { class: "crate-tracks", "data-crate-tracks": "", tabindex: "0", onkeydown: crate::platform::on_ui(on_key), "data-listen": "",
            p { class: "crate-explainer", "data-crate-explainer": "", "Listen → skip or keep → rate the keepers → buy" }
            nav { class: "crate-filters", aria_label: "Show", "data-crate-filters": "",
                for f in FILTERS {
                    {
                        let n = count(f);
                        let st = Rc::clone(&st);
                        rsx! {
                            button {
                                key: "{filter_id(f)}",
                                r#type: "button",
                                class: if filter == f { "crate-filter active" } else { "crate-filter " },
                                aria_pressed: if filter == f { "true" } else { "false" },
                                "data-filter": filter_id(f),
                                onclick: crate::platform::on_ui(move |_| {
                                    {
                                        let mut s = st.borrow_mut();
                                        s.filter = f;
                                        s.open = None;
                                        s.sticky_key = None;
                                    }
                                    let mut b = bump;
                                    b();
                                }),
                                "{core_crates::filter_label(f)} "
                                span { class: "discover-count", "data-filter-count": "{n}", "{n}" }
                            }
                        }
                    }
                }
            }
            div { class: "discover-toolbar",
                button { class: "discover-button", "data-find-all": "", disabled: running,
                    title: "Look up every track not looked up yet, one at a time",
                    onclick: crate::platform::on_ui(move |_| service::find_all(&id_for_find)),
                    {find_all_text}
                }
                if running {
                    button { class: "discover-button subtle", "data-stop-find": "", onclick: crate::platform::on_ui(move |_| service::stop_find_all()), "Stop" }
                }
                label { class: "discover-hint",
                    title: "On: the player stops at the end of each track until you skip, keep or rate it. Off: continuous play moves on, and Just played asks about the track that ended.",
                    input { r#type: "checkbox", "data-wait-verdict": "", checked: wait,
                        onchange: crate::platform::on_ui(move |e: Event<FormData>| {
                            let on = e.checked();
                            st_wait.borrow_mut().wait_for_verdict = on;
                            browser::local_set(WAIT_KEY, if on { "1" } else { "0" });
                            let id = st_wait.borrow().crate_id.clone();
                            offer_to_player(&st_wait, &id);
                            let mut b = bump;
                            b();
                        }),
                    }
                    " wait for my verdict before the next track"
                }
            }
            {jp_view}
            {report}
            if visible.is_empty() {
                p { class: "discover-empty-why", "data-filter-empty": "", "{empty_text}" }
            }
            ol { class: "discover-list crate-items", {rows.into_iter()} }
            section { class: "discover-section", "data-section": "add-tracks",
                h2 { "Add tracks" }
                p { class: "discover-hint", "One per line, “Artist - Title”." }
                textarea { class: "discover-input crate-add", "data-add-tracks": "", rows: "3", value: "{add_text}",
                    oninput: crate::platform::on_ui(move |e: Event<FormData>| {
                        st_add.borrow_mut().add_text = e.value();
                        let mut b = bump;
                        b();
                    }),
                    onkeydown: move |e| e.stop_propagation(),
                }
                div { class: "discover-toolbar",
                    button { class: "discover-button", "data-add-tracks-button": "", disabled: add_text.trim().is_empty(),
                        onclick: crate::platform::on_ui(move |_| {
                            let Some(c) = service::get(&add_id) else { return };
                            let text = st_add2.borrow().add_text.clone();
                            let (added, skipped) = service::add_items(&c, &text);
                            let mut s = st_add2.borrow_mut();
                            s.add_result = Some(format!(
                                "Added {added}{}.",
                                if skipped > 0 { format!(", skipped {skipped} (no “ - ” between artist and title, or already in the list)") } else { String::new() }
                            ));
                            if added > 0 {
                                s.add_text = String::new();
                            }
                            drop(s);
                            let mut b = bump;
                            b();
                        }),
                        "Add"
                    }
                    if let Some(r) = add_result {
                        span { class: "discover-hint", "data-add-result": "", "{r}" }
                    }
                }
            }
        }
    }
}

/// The SoundCloud widget (`soundcloud-widget.js` driving the card's iframe). The web only for now: on
/// Android the iframe shows, and the card says the in-page controls are not there yet.
#[cfg(target_arch = "wasm32")]
mod widget {
    use std::rc::Rc;
    use std::time::Duration;

    use dioxus::prelude::*;
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;

    use super::{St, on_widget};
    use crate::browser;
    use crate::js::{self, DotNetRef};

    pub type Handle = DotNetRef;

    pub fn widget_call(name: &str) {
        let selector = "[data-soundcloud-widget]";
        let name = name.to_owned();
        crate::platform::spawn(async move {
            if let (Some(module), Some(frame)) = (widget_module().await, frame(selector)) {
                call_export(&module, &name, &[frame.into()]);
            }
        });
    }

    fn frame(selector: &str) -> Option<web_sys::Element> {
        browser::document().and_then(|d| d.query_selector(selector).ok().flatten())
    }

    /// `import("/soundcloud-widget.js")`, at run time like the other modules.
    async fn widget_module() -> Option<JsValue> {
        let import = js_sys::Function::new_with_args("u", "return import(u)");
        let promise = import
            .call1(&JsValue::NULL, &JsValue::from_str("/soundcloud-widget.js"))
            .ok()?
            .dyn_into::<js_sys::Promise>()
            .ok()?;
        wasm_bindgen_futures::JsFuture::from(promise).await.ok()
    }

    fn call_export(module: &JsValue, name: &str, args: &[JsValue]) -> Option<JsValue> {
        let f = js_sys::Reflect::get(module, &JsValue::from_str(name))
            .ok()?
            .dyn_into::<js_sys::Function>()
            .ok()?;
        let array: js_sys::Array = args.iter().collect();
        f.apply(module, &array).ok()
    }

    /// Binds the SoundCloud widget in the card's iframe; its events come back here.
    pub async fn attach_widget(st: St, tick: Signal<u64>) {
        browser::sleep(Duration::ZERO).await;
        let Some(frame) = frame("[data-soundcloud-widget]") else {
            return;
        };
        let Some(module) = widget_module().await else {
            st.borrow_mut().widget_error = Some("The SoundCloud player did not load".to_owned());
            return;
        };
        let st2 = Rc::clone(&st);
        let handler = DotNetRef::new(move |_name, args| {
            let evt = js::arg_string(args, 0).unwrap_or_default();
            on_widget(&st2, tick, &evt);
        });
        let value = handler.value().clone();
        st.borrow_mut().widget_ref = Some(handler);
        if let Some(p) = call_export(&module, "attach", &[frame.into(), value])
            .and_then(|p| p.dyn_into::<js_sys::Promise>().ok())
            && let Err(e) = wasm_bindgen_futures::JsFuture::from(p).await
        {
            st.borrow_mut().widget_error = Some(browser::js_error_text(&e));
            let mut t = tick;
            if let Ok(mut v) = t.try_write() {
                *v += 1;
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod widget {
    use dioxus::prelude::*;

    use super::St;

    pub struct Handle;

    pub fn widget_call(_name: &str) {}

    pub async fn attach_widget(st: St, tick: Signal<u64>) {
        st.borrow_mut().widget_error =
            Some("SoundCloud previews do not play inside the Android app yet.".to_owned());
        let mut t = tick;
        if let Ok(mut v) = t.try_write() {
            *v += 1;
        }
    }
}

use widget::{attach_widget, widget_call};

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
/// From soundcloud-widget.js: ready, play, pause, finish, error.
fn on_widget(st: &St, tick: Signal<u64>, evt: &str) {
    match evt {
        "play" => {
            st.borrow_mut().widget_playing = true;
            if is_playing_state(player::state()) {
                player::pause();
            }
        }
        "pause" => st.borrow_mut().widget_playing = false,
        "finish" => {
            st.borrow_mut().widget_playing = false;
            let id = st.borrow().crate_id.clone();
            if let Some(c) = service::get(&id) {
                let cur = current_of(st, &c);
                move_to(st, tick, next_after(&c, cur.as_ref()), true);
            }
        }
        "error" => {
            let mut s = st.borrow_mut();
            s.widget_playing = false;
            s.widget_error = Some("SoundCloud would not play it (private, removed or not available here). Skip it, or find it on Bandcamp or Beatport.".to_owned());
        }
        _ => {}
    }
    let mut t = tick;
    if let Ok(mut v) = t.try_write() {
        *v += 1;
    }
}
