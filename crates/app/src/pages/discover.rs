//! `Pages/DiscoverPage.razor` and `Components/ListenTab.razor`: track
//! discovery (ADR 20261025-54). Three tabs: Listen (the queue, pass 1),
//! Shortlist (liked tracks to decide, and what to buy), Seeds (the watch list).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use dioxus::prelude::*;
use tgd_core::discover::api::audio_url;
use tgd_core::discover::genres;
use tgd_core::discover::queue::QueueItem;
use tgd_core::discover::state::{Decision, Pass1, Seed, TrackState};
use tgd_core::models::playable_item::{self, DISCOVER_PREFIX, DiscoverPreview};

use crate::browser;
use crate::components::discover::{
    CandidateList, CrateChips, DiscoverStars, RefreshReport, SaveStatusBlock,
};
use crate::components::seeds_tab::{SeedsTab, row_id};
use crate::notify;
use crate::router;
use crate::services::discover::{self as service, plural};
use crate::services::drive::DriveError;
use crate::services::player::{self, PlaybackState, Row};
use crate::services::{auth, crates};

/// Loads Discover once for a page: `(loaded, error)`.
pub fn use_discover_load() -> (Signal<bool>, Signal<Option<String>>) {
    let loaded = use_signal(service::is_loaded);
    let error = use_signal(|| None::<String>);
    use_hook(move || {
        spawn(async move {
            match service::ensure_loaded().await {
                Ok(()) => crate::components::discover::set_safe(loaded, true),
                Err(DriveError::Auth(_)) => {
                    let route = router::current();
                    auth::handle_expired(Some(&route)).await;
                }
                Err(e) => crate::components::discover::set_safe(
                    error,
                    Some(format!("Could not load Discover: {e}")),
                ),
            }
        });
    });
    (loaded, error)
}

/// `(current file id, state)`, changing only when one of them does: progress
/// ticks would otherwise re-render the page several times a second.
pub fn use_player_key() -> Memo<(Option<String>, PlaybackState)> {
    use_memo(|| {
        notify::watch_player();
        (player::current_file_id(), player::state())
    })
}

/// The Discover item the player is on, if it is one.
#[must_use]
pub fn playing_key(file_id: Option<&str>) -> Option<String> {
    file_id
        .filter(|id| playable_item::is_discover_id(Some(id)))
        .map(|id| id[DISCOVER_PREFIX.len()..].to_owned())
}

#[must_use]
pub fn is_playing_state(state: PlaybackState) -> bool {
    matches!(state, PlaybackState::Playing | PlaybackState::Loading)
}

/// `TimeSpan.FromSeconds(s).ToString("m\:ss")`.
#[must_use]
pub fn length(seconds: f64) -> String {
    if seconds <= 0.0 {
        return String::new();
    }
    let total = seconds as i64;
    format!("{}:{:02}", (total / 60) % 60, total % 60)
}

/// Plays or pauses a row in the player bar, signing in again when the token is gone.
pub fn toggle_row(row: Row) {
    crate::platform::spawn(async move {
        if auth::get_token().await.filter(|t| !t.is_empty()).is_none() {
            let route = router::current();
            auth::handle_expired(Some(&route)).await;
            return;
        }
        player::toggle(row).await;
    });
}

/// Opens a store page in a new tab.
pub fn open_tab(url: &str) {
    #[cfg(target_arch = "wasm32")]
    if let Some(w) = browser::window() {
        let _ = w.open_with_url_and_target_and_features(url, "_blank", "noopener");
    }
    #[cfg(not(target_arch = "wasm32"))]
    crate::platform::native::open_external(url);
}

type Entries = Rc<RefCell<HashMap<String, Row>>>;

/// One row per queue item, kept so the player's by-reference row checks hold.
fn entry_for(entries: &Entries, q: &QueueItem) -> Row {
    if let Some(e) = entries.borrow().get(&q.track_key) {
        return Rc::clone(e);
    }
    let stream = audio_url(q.track.track_id, &q.release.url);
    let page = q
        .track
        .track_url
        .clone()
        .unwrap_or_else(|| q.release.url.clone());
    let row: Row = Rc::new(playable_item::discover(DiscoverPreview {
        track_key: &q.track_key,
        title: &q.track.title,
        artist: &q.track.artist,
        duration: q.track.duration,
        stream_url: &stream,
        page_url: Some(&page),
        label: q.release.label.as_deref(),
        release_title: Some(&q.release.title),
    }));
    entries
        .borrow_mut()
        .insert(q.track_key.clone(), Rc::clone(&row));
    row
}

#[component]
pub fn Discover(genre: String, tab: Option<String>) -> Element {
    {
        let g = genre.clone();
        use_effect(use_reactive!(|g| browser::set_title(&format!(
            "Discover {g} · Cloud Booth"
        ))));
    }
    notify::watch_discover();
    let (loaded, load_error) = use_discover_load();
    let player_key = use_player_key();
    let entries: Entries = use_hook(|| Rc::new(RefCell::new(HashMap::new())));
    let offered: Rc<RefCell<Option<String>>> = use_hook(|| Rc::new(RefCell::new(None)));
    let mut copied = use_signal(|| false);
    let mut look_up_errors = use_signal(HashMap::<String, String>::new);

    // The queue the player may have adopted stays; only the offer goes.
    {
        let g = genre.clone();
        use_drop(move || player::withdraw_offer(&format!("discover:{g}")));
    }
    // OnParametersSet: a new tab or genre forgets "Copied."
    {
        let t = tab.clone();
        let g = genre.clone();
        use_effect(use_reactive!(|t, g| {
            let _ = (t, g);
            copied.set(false);
        }));
    }

    let known = genres::is_genre(Some(&genre));
    let header = rsx! {
        header { class: "discover-header",
            div { class: "discover-heading",
                h1 { class: "discover-title",
                    "Discover "
                    span { class: "discover-genre", "{genre}" }
                }
                span { class: "discover-subtitle", "{genres::name(&genre)}" }
            }
            SaveStatusBlock {}
        }
    };

    let body = if !known {
        rsx! {
            p { class: "state-message", "Unknown genre \"{genre}\". Discover has Z, H, P and C." }
        }
    } else if let Some(err) = load_error() {
        rsx! {
            p { class: "state-message error", role: "alert", "{err}" }
        }
    } else if !loaded() {
        rsx! {
            p { class: "state-message", "Loading the collection…" }
        }
    } else {
        let queue = service::queue_of(&genre);
        let shortlist = service::shortlist(&genre);
        let liked = service::liked(&genre);
        let seeds = service::seeds_of(&genre);
        let default_tab = if seeds.is_empty() { "seeds" } else { "listen" };
        let current_tab = tab.clone().unwrap_or_else(|| default_tab.to_owned());
        let tab_is = |t: &str| current_tab == t;
        let tab_class = |t: &str| {
            if current_tab == t {
                "discover-tab active"
            } else {
                "discover-tab "
            }
        };
        let selected = |t: &str| if current_tab == t { "true" } else { "false" };

        let content = if tab_is("listen") {
            // The Listen queue is the player's queue while one of its tracks
            // plays, like a playlist page's rows. Offered only when it changed.
            let playable: Vec<&QueueItem> = queue.iter().filter(|q| q.track.playable).collect();
            let signature = format!(
                "{genre}|{}",
                playable
                    .iter()
                    .map(|q| q.track_key.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            );
            if offered.borrow().as_deref() != Some(signature.as_str()) {
                *offered.borrow_mut() = Some(signature);
                let rows: Vec<Row> = playable.iter().map(|q| entry_for(&entries, q)).collect();
                let id = format!("discover:{genre}");
                spawn(async move { player::offer_queue(&id, &rows) });
            }
            let (file_id, state) = player_key();
            rsx! {
                ListenTab {
                    genre: genre.clone(),
                    queue: queue.clone(),
                    seeds: seeds.clone(),
                    playing_key: playing_key(file_id.as_deref()),
                    playing: is_playing_state(state),
                    entries: EntriesProp(Rc::clone(&entries)),
                }
            }
        } else if tab_is("shortlist") {
            let copy_list = shortlist.clone();
            rsx! {
                section { class: "discover-section", "data-section": "to-decide",
                    h2 { "Liked and maybe " span { class: "discover-count", "{liked.len()}" } }
                    if liked.is_empty() {
                        p { class: "discover-hint", "Tracks you like or mark \"maybe\" in Listen wait here for a rating and a buy-or-skip." }
                    } else {
                        ul { class: "discover-list",
                            for t in liked.iter().cloned() {
                                LikedRow { key: "{t.key}", track: t.clone(), error: look_up_errors.read().get(&t.key).cloned(),
                                    on_look_up: move |key: String| {
                                        look_up_errors.write().remove(&key);
                                        spawn(async move {
                                            if let Some(err) = service::look_up(&key).await
                                                && let Ok(mut m) = look_up_errors.try_write()
                                            {
                                                m.insert(key, err);
                                            }
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
                section { class: "discover-section", "data-section": "to-buy",
                    h2 { "To buy " span { class: "discover-count", "{shortlist.len()}" } }
                    if shortlist.is_empty() {
                        p { class: "discover-hint", "Nothing to buy yet in {genre}." }
                    } else {
                        div { class: "discover-toolbar",
                            button {
                                class: "discover-button",
                                "data-copy-links": "",
                                onclick: crate::platform::on_ui(move |_| {
                                    let text = crates::shortlist_links(&copy_list);
                                    spawn(async move {
                                        let ok = crates::copy_to_clipboard(&text).await;
                                        crate::components::discover::set_safe(copied, ok);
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
                                    let key = t.key.clone();
                                    let (k1, k2) = (key.clone(), key.clone());
                                    rsx! {
                                        li { key: "{key}", class: "discover-row", "data-shortlisted": "{key}",
                                            div { class: "discover-row-main",
                                                span { class: "discover-stars-static", {"★".repeat(t.rating.unwrap_or(0).max(0) as usize)} }
                                                span { class: "discover-row-title",
                                                    "{t.artist.clone().unwrap_or_default()} – {t.title.clone().unwrap_or_default()}"
                                                }
                                                span { class: "discover-row-meta", "{row_meta(&t)}" }
                                            }
                                            div { class: "discover-row-actions",
                                                if let Some(url) = t.release_url.clone() {
                                                    a { class: "discover-link", href: "{url}", target: "_blank", rel: "noopener noreferrer", "data-buy-link": "",
                                                        "Buy on Bandcamp ↗"
                                                    }
                                                }
                                                button { class: "discover-button", "data-bought": "",
                                                    onclick: crate::platform::on_ui(move |_| service::judge_track(&k1, None, None, None, Some(true))),
                                                    "Bought"
                                                }
                                                button { class: "discover-button", "data-remove": "",
                                                    onclick: crate::platform::on_ui(move |_| service::judge_track(&k2, None, Some(Decision::Skip), None, None)),
                                                    "Remove"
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
        } else {
            rsx! {
                SeedsTab { genre: genre.clone() }
            }
        };

        rsx! {
            // The genre's crates (named lists such as a friend's set), kept apart from this seed queue.
            CrateChips { genre: genre.clone() }
            nav { class: "discover-tabs", role: "tablist",
                a { role: "tab", class: tab_class("listen"), aria_selected: selected("listen"),
                    href: "discover/{genre}/listen", "data-tab": "listen",
                    "Listen "
                    span { class: "discover-count", "data-queue-count": "{queue.len()}", "{queue.len()}" }
                }
                a { role: "tab", class: tab_class("shortlist"), aria_selected: selected("shortlist"),
                    href: "discover/{genre}/shortlist", "data-tab": "shortlist",
                    "Shortlist "
                    span { class: "discover-count", "data-shortlist-count": "{shortlist.len()}", "{shortlist.len()}" }
                }
                a { role: "tab", class: tab_class("seeds"), aria_selected: selected("seeds"),
                    href: "discover/{genre}/seeds", "data-tab": "seeds",
                    "Seeds "
                    span { class: "discover-count", "data-seed-count": "{seeds.len()}", "{seeds.len()}" }
                }
            }
            {content}
        }
    };

    rsx! {
        div { class: "discover", "data-discover": "{genre}",
            {header}
            {body}
        }
    }
}

/// "Label · Release (2024-05-01) · note".
fn row_meta(t: &TrackState) -> String {
    let date = t
        .release_date
        .map_or(String::new(), |d| format!("({})", d.format("%Y-%m-%d")));
    let note = t
        .note
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .map_or(String::new(), |n| format!(" · {n}"));
    format!(
        "{} · {} {date}{note}",
        t.label.clone().unwrap_or_default(),
        t.release_title.clone().unwrap_or_default()
    )
}

#[component]
fn LikedRow(track: TrackState, error: Option<String>, on_look_up: EventHandler<String>) -> Element {
    let t = track;
    let title = match &t.artist {
        None => t.title.clone().unwrap_or_default(),
        Some(a) => format!("{a} – {}", t.title.clone().unwrap_or_default()),
    };
    let (k1, k2, k3, k4) = (t.key.clone(), t.key.clone(), t.key.clone(), t.key.clone());
    rsx! {
        li { class: "discover-row", "data-liked": "{t.key}",
            div { class: "discover-row-main",
                span { class: "discover-badge", if t.pass1 == Some(Pass1::Like) { "♥" } else { "?" } }
                span { class: "discover-row-title", "data-liked-title": "", "{title}" }
                span { class: "discover-row-meta", "{row_meta(&t)}" }
            }
            div { class: "discover-row-actions",
                if t.artist.is_none() {
                    // Known only by its URL (starter list): one release-page read on a click.
                    button { class: "discover-button", "data-look-up": "", onclick: crate::platform::on_ui(move |_| on_look_up.call(k4.clone())), "Look up" }
                    if let Some(err) = error {
                        span { class: "discover-warn", "{err}" }
                    }
                }
                DiscoverStars { value: t.rating, on_rate: move |r: i32| service::judge_track(&k1, Some(r), None, None, None) }
                button { class: "discover-button buy", "data-buy": "",
                    onclick: crate::platform::on_ui(move |_| service::judge_track(&k2, None, Some(Decision::Buy), None, None)),
                    "Buy"
                }
                button { class: "discover-button", "data-dont-buy": "",
                    onclick: crate::platform::on_ui(move |_| service::judge_track(&k3, None, Some(Decision::Skip), None, None)),
                    "Don't buy"
                }
                if let Some(link) = t.track_url.clone().or_else(|| t.release_url.clone()) {
                    a { class: "discover-link", href: "{link}", target: "_blank", rel: "noopener noreferrer", "Bandcamp ↗" }
                }
            }
        }
    }
}

/// The page's row cache as a property: equal only to itself.
#[derive(Clone)]
pub struct EntriesProp(Entries);

impl PartialEq for EntriesProp {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Default)]
struct ListenState {
    current: Option<QueueItem>,
    last_item: Option<QueueItem>,
    note: Option<String>,
    last_playing_key: Option<String>,
    last_notified: Option<String>,
}

/// Pass 1 (ADR 20261025-54 §5): one track at a time, oldest release first.
/// Skip / Maybe / Like move on; a rating, Buy and a note stay on the track
/// until one of those three. Keys: S skip, M maybe, L like, 1–5 rate, B buy,
/// N note, O open on Bandcamp, Shift+S skip the release, U undo, P play/pause.
/// While a preview plays, the card follows the player, and a verdict starts
/// the next track.
#[component]
fn ListenTab(
    genre: String,
    queue: Vec<QueueItem>,
    seeds: Vec<Seed>,
    playing_key: Option<String>,
    playing: bool,
    entries: EntriesProp,
) -> Element {
    notify::watch_discover();
    let st: Rc<RefCell<ListenState>> = use_hook(|| Rc::new(RefCell::new(ListenState::default())));
    let mut tick = use_signal(|| 0_u64);
    let entries = entries.0;

    // OnParametersSet: the player moved on by itself (continuous play, Next
    // in the bar, a remote): follow it.
    {
        let mut s = st.borrow_mut();
        if playing_key != s.last_playing_key {
            s.last_playing_key = playing_key.clone();
            if let Some(p) = queue
                .iter()
                .find(|q| Some(&q.track_key) == playing_key.as_ref())
            {
                s.current = Some(p.clone());
            }
        }
        // The card's track left the queue elsewhere (other device, release skipped): move on.
        if let Some(c) = &s.current
            && !queue.iter().any(|q| q.track_key == c.track_key)
            && !service::is_judged(&c.track_key)
        {
            s.current = None;
        }
        if s.current.is_none() {
            s.current = queue.first().cloned();
        }
    }
    let current = st.borrow().current.clone();

    // A verdict moved the card on while a preview was playing: play the new card.
    {
        let key = current.as_ref().map(|q| q.track_key.clone());
        let mut s = st.borrow_mut();
        if key != s.last_notified {
            s.last_notified = key;
            if let Some(q) = &current
                && q.track.playable
                && playing
                && playing_key.as_ref().is_some_and(|p| *p != q.track_key)
            {
                let row = entry_for(&entries, q);
                spawn(async move { toggle_row(row) });
            }
        }
    }

    let toggle = {
        let entries = Rc::clone(&entries);
        move |q: QueueItem| {
            if q.track.playable {
                toggle_row(entry_for(&entries, &q));
            }
        }
    };

    // Moves the card to the next unjudged track after `at`.
    let next = {
        let st = Rc::clone(&st);
        let queue = queue.clone();
        move || {
            let mut s = st.borrow_mut();
            let at = s
                .current
                .as_ref()
                .and_then(|c| queue.iter().position(|q| q.track_key == c.track_key));
            let skip = at.map_or(0, |i| i + 1);
            s.current = queue
                .iter()
                .skip(skip)
                .find(|q| !service::is_judged(&q.track_key))
                .or_else(|| queue.iter().find(|q| !service::is_judged(&q.track_key)))
                .cloned();
            s.note = None;
        }
    };

    let verdict = {
        let st = Rc::clone(&st);
        let next = next.clone();
        move |v: Pass1| {
            let Some(item) = st.borrow().current.clone() else {
                return;
            };
            service::judge_item(&item, Some(v), None, None, None);
            st.borrow_mut().last_item = Some(item);
            next();
            tick += 1;
        }
    };
    let rate = {
        let st = Rc::clone(&st);
        move |stars: i32| {
            let Some(item) = st.borrow().current.clone() else {
                return;
            };
            service::judge_item(&item, None, Some(stars), None, None);
            st.borrow_mut().last_item = Some(item);
            tick += 1;
        }
    };
    let buy = {
        let st = Rc::clone(&st);
        move || {
            let Some(item) = st.borrow().current.clone() else {
                return;
            };
            let already =
                service::track(&item.track_key).and_then(|t| t.decision) == Some(Decision::Buy);
            service::judge_item(
                &item,
                Some(Pass1::Like),
                None,
                Some(if already {
                    Decision::Skip
                } else {
                    Decision::Buy
                }),
                None,
            );
            st.borrow_mut().last_item = Some(item);
            tick += 1;
        }
    };
    let set_note = {
        let st = Rc::clone(&st);
        move |text: String| {
            let Some(item) = st.borrow().current.clone() else {
                return;
            };
            st.borrow_mut().note = Some(text.clone());
            service::judge_item(&item, None, None, None, Some(text));
            st.borrow_mut().last_item = Some(item);
            tick += 1;
        }
    };
    let skip_release = {
        let st = Rc::clone(&st);
        let queue = queue.clone();
        let next = next.clone();
        move || {
            let Some(item) = st.borrow().current.clone() else {
                return;
            };
            service::skip_release(&item, &queue);
            st.borrow_mut().last_item = Some(item);
            next();
            tick += 1;
        }
    };
    // Clears the last verdict and brings that track back onto the card. It stays "heard".
    let undo = {
        let st = Rc::clone(&st);
        move || {
            let Some(last) = st.borrow_mut().last_item.take() else {
                return;
            };
            service::clear_verdict(&last.track_key);
            st.borrow_mut().current = Some(last);
            tick += 1;
        }
    };
    let select = {
        let st = Rc::clone(&st);
        move |q: QueueItem| {
            let mut s = st.borrow_mut();
            s.current = Some(q);
            s.note = None;
            drop(s);
            tick += 1;
        }
    };

    let on_key = {
        let (mut verdict, mut rate, mut buy, mut skip_release, mut undo, toggle) = (
            verdict.clone(),
            rate.clone(),
            buy.clone(),
            skip_release.clone(),
            undo.clone(),
            toggle.clone(),
        );
        let st = Rc::clone(&st);
        move |e: KeyboardEvent| {
            let m = e.modifiers();
            if m.ctrl() || m.meta() || m.alt() {
                return;
            }
            let Key::Character(k) = e.key() else {
                return;
            };
            let current = st.borrow().current.clone();
            match k.as_str() {
                "s" | "x" => verdict(Pass1::Skip),
                "S" if m.shift() => skip_release(),
                "m" => verdict(Pass1::Maybe),
                "l" | "+" => verdict(Pass1::Like),
                "b" => buy(),
                "u" => undo(),
                "n" => {
                    e.prevent_default();
                    spawn(async {
                        browser::sleep(Duration::ZERO).await;
                        browser::focus_selector("[data-listen] [data-note]");
                    });
                }
                "o" => {
                    if let Some(item) = current {
                        open_tab(
                            &item
                                .track
                                .track_url
                                .clone()
                                .unwrap_or(item.release.url.clone()),
                        );
                    }
                }
                "1" | "2" | "3" | "4" | "5" => rate(k.parse().unwrap_or(0)),
                "p" => {
                    if let Some(item) = current {
                        toggle(item);
                    }
                }
                _ => {}
            }
        }
    };

    let _ = tick();
    let refresh_bar = if seeds.is_empty() {
        rsx! {}
    } else {
        let searching = service::searching();
        let g = genre.clone();
        rsx! {
            div { class: "discover-toolbar",
                button {
                    class: "discover-button",
                    "data-refresh-all": "",
                    disabled: searching,
                    title: "Look on Bandcamp for releases newer than each watched seed's heard-through date",
                    onclick: crate::platform::on_ui(move |_| service::refresh_genre(&g)),
                    if searching { "Checking…" } else { "Refresh seeds" }
                }
                span { class: "discover-hint", "Checks your {plural(seeds.len(), \"watched seed\")} on Bandcamp for new releases." }
            }
        }
    };

    let main = match current {
        None => empty_queue(&genre, &seeds),
        Some(item) => {
            let judged = service::track(&item.track_key);
            let note_value = judged
                .as_ref()
                .and_then(|j| j.note.clone())
                .or_else(|| st.borrow().note.clone())
                .unwrap_or_default();
            let here = playing && playing_key.as_deref() == Some(item.track_key.as_str());
            let buy_on = judged.as_ref().and_then(|j| j.decision) == Some(Decision::Buy);
            let up_next: Vec<QueueItem> = queue
                .iter()
                .filter(|q| q.track_key != item.track_key)
                .take(40)
                .cloned()
                .collect();
            let next_count =
                queue.len() - usize::from(queue.iter().any(|q| q.track_key == item.track_key));
            let open_url = item
                .track
                .track_url
                .clone()
                .unwrap_or_else(|| item.release.url.clone());
            let tags = item
                .release
                .tags
                .iter()
                .take(6)
                .cloned()
                .collect::<Vec<_>>()
                .join(" · ");
            let release_meta = format!(
                "{} {}",
                item.release.artist,
                item.release
                    .date
                    .map_or(String::new(), |d| format!("· {}", d.format("%Y-%m-%d")))
            );
            let number = item.track.number.map_or(String::new(), |n| n.to_string());
            let it = item.clone();
            let (mut v1, mut v2, mut v3) = (verdict.clone(), verdict.clone(), verdict.clone());
            let (mut buy1, mut skip1, mut undo1, mut note1, toggle1) = (
                buy.clone(),
                skip_release.clone(),
                undo.clone(),
                set_note.clone(),
                toggle.clone(),
            );
            let has_last = st.borrow().last_item.is_some();
            rsx! {
                article { class: "discover-card", "data-current": "{item.track_key}",
                    div { class: "discover-card-release",
                        span { class: "discover-label", "{item.release.label.clone().unwrap_or_default()}" }
                        a { class: "discover-release-title", href: "{item.release.url}", target: "_blank", rel: "noopener noreferrer", "{item.release.title}" }
                        span { class: "discover-row-meta", "{release_meta}" }
                        if !item.release.tags.is_empty() {
                            span { class: "discover-tags", "{tags}" }
                        }
                    }
                    div { class: "discover-card-track",
                        span { class: "discover-track-number", "{number}" }
                        span { class: "discover-track-title", "data-track-title": "", "{item.track.title}" }
                        span { class: "discover-track-artist", "{item.track.artist}" }
                        span { class: "discover-track-length", "{length(item.track.duration)}" }
                    }
                    div { class: "discover-play",
                        if item.track.playable {
                            button {
                                class: if here { "discover-button discover-play-button on" } else { "discover-button discover-play-button " },
                                "data-play-preview": "",
                                title: "Play or pause (P)",
                                onclick: crate::platform::on_ui(move |_| toggle1(it.clone())),
                                if here { "❚❚ Pause" } else { "▶ Play" }
                            }
                            span { class: "discover-hint", "Bandcamp stream · plays in the player bar" }
                        } else {
                            span { class: "discover-hint", "data-not-playable": "", "Not streamable here: open it on Bandcamp." }
                        }
                    }
                    div { class: "discover-verdicts",
                        button { class: "discover-verdict skip", "data-verdict": "skip", title: "Skip (S)", onclick: crate::platform::on_ui(move |_| v1(Pass1::Skip)), "✕ Skip" }
                        button { class: "discover-verdict maybe", "data-verdict": "maybe", title: "Maybe (M)", onclick: crate::platform::on_ui(move |_| v2(Pass1::Maybe)), "? Maybe" }
                        button { class: "discover-verdict like", "data-verdict": "like", title: "Like (L)", onclick: crate::platform::on_ui(move |_| v3(Pass1::Like)), "♥ Like" }
                    }
                    div { class: "discover-card-extra",
                        DiscoverStars { value: judged.as_ref().and_then(|j| j.rating), on_rate: rate.clone() }
                        button { class: if buy_on { "discover-button buy on" } else { "discover-button buy " }, "data-buy": "", title: "Buy (B)", onclick: crate::platform::on_ui(move |_| buy1()), "Buy" }
                        input {
                            class: "discover-input discover-note",
                            "data-note": "",
                            placeholder: "Note (N)",
                            value: "{note_value}",
                            onchange: crate::platform::on_ui(move |e: Event<FormData>| note1(e.value())),
                            onkeydown: move |e| e.stop_propagation(),
                        }
                        a { class: "discover-link", "data-open": "", href: "{open_url}", target: "_blank", rel: "noopener noreferrer", title: "Open on Bandcamp (O)", "Bandcamp ↗" }
                        button { class: "discover-button", "data-skip-release": "", title: "Skip the whole release (Shift+S)", onclick: crate::platform::on_ui(move |_| skip1()), "Skip release" }
                        if has_last {
                            button { class: "discover-button", "data-undo": "", title: "Undo (U)", onclick: crate::platform::on_ui(move |_| undo1()), "Undo" }
                        }
                    }
                }
                h2 { class: "discover-upnext",
                    "Up next "
                    span { class: "discover-count", "{next_count}" }
                }
                ol { class: "discover-list discover-queue",
                    for q in up_next {
                        {
                            let mut select = select.clone();
                            let qq = q.clone();
                            let date = q.release.date.map_or(String::new(), |d| format!("({})", d.format("%Y-%m-%d")));
                            rsx! {
                                li { key: "{q.track_key}", class: "discover-row", "data-queued": "{q.track_key}",
                                    onclick: crate::platform::on_ui(move |_| select(qq.clone())),
                                    span { class: "discover-row-title", "{q.track.artist} – {q.track.title}" }
                                    span { class: "discover-row-meta",
                                        "{q.release.label.clone().unwrap_or_default()} · {q.release.title} {date}"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    };

    rsx! {
        section { class: "discover-listen", tabindex: "0", onkeydown: crate::platform::on_ui(on_key), "data-listen": "",
            {refresh_bar}
            RefreshReport { genre: genre.clone() }
            {main}
        }
    }
}

/// "Carnivor Records, through 2026-10-25; Darker Sounds, all releases read".
fn seed_list(seeds: &[Seed]) -> String {
    seeds
        .iter()
        .map(|s| match &s.watermark {
            Some(w) => format!("{}, through {w}", s.name),
            None if service::has_more(&s.key) => format!("{}, older releases not read yet", s.name),
            None => s.name.clone(),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn empty_queue(genre: &str, seeds: &[Seed]) -> Element {
    let has_url = |s: &Seed| {
        s.bandcamp_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty())
    };
    let searchable: Vec<Seed> = seeds.iter().filter(|s| has_url(s)).cloned().collect();
    let no_url: Vec<Seed> = seeds
        .iter()
        .filter(|s| !has_url(s) && !s.not_on_bandcamp)
        .cloned()
        .collect();
    let offsite: Vec<Seed> = seeds
        .iter()
        .filter(|s| s.not_on_bandcamp)
        .cloned()
        .collect();
    let not_checked: Vec<Seed> = searchable
        .iter()
        .filter(|s| !service::progress_of(&s.key).refreshed)
        .cloned()
        .collect();
    let why = if seeds.is_empty() {
        rsx! {
            p { class: "discover-empty-why", "data-empty-why": "",
                "You are not watching any labels or artists in {genre} yet, so there is nothing to hear."
            }
        }
    } else if searchable.is_empty() {
        rsx! {
            p { class: "discover-empty-why", "data-empty-why": "",
                "Nothing to hear: none of your {plural(seeds.len(), \"watched seed\")} can be searched on Bandcamp."
            }
        }
    } else if !not_checked.is_empty() {
        let who = if not_checked.len() == searchable.len() {
            if searchable.len() == 1 {
                "your watched seed has".to_owned()
            } else {
                format!("your {} watched seeds have", searchable.len())
            }
        } else {
            format!(
                "{} of your {} watched seeds have",
                not_checked.len(),
                searchable.len()
            )
        };
        rsx! {
            p { class: "discover-empty-why", "data-empty-why": "",
                "Nothing in the queue yet: {who} not been checked this session ({seed_list(&not_checked)}). Press "
                strong { "Refresh seeds" }
                " to look for new releases."
            }
        }
    } else {
        rsx! {
            p { class: "discover-empty-why", "data-empty-why": "",
                "You've heard everything from your {plural(searchable.len(), \"watched seed\")} ({seed_list(&searchable)})."
            }
        }
    };
    let via = |s: &Seed| {
        let labels = service::watched_labels_of(s.kind, &s.name, &s.genre);
        if labels.is_empty() {
            String::new()
        } else {
            format!(" (releases via {})", labels.join(", "))
        }
    };
    let offsite_text = offsite
        .iter()
        .map(|s| format!("{}{}", s.name, via(s)))
        .collect::<Vec<_>>()
        .join(", ");
    let suggestions = service::suggestions(genre, 6);
    rsx! {
        div { class: "discover-empty", "data-queue-empty": "",
            {why}
            if !no_url.is_empty() {
                p { class: "discover-warn", "data-missing-url": "",
                    "No Bandcamp URL, so never searched: "
                    for (i, s) in no_url.iter().enumerate() {
                        if i > 0 { ", " }
                        a { href: "discover/{genre}/seeds#{row_id(s)}", "data-missing-url-seed": "{s.name}", "{s.name}" }
                    }
                    ". Set a URL under Seeds, or mark it “not on Bandcamp”."
                }
            }
            if !offsite.is_empty() {
                p { class: "discover-hint", "data-offsite": "", "Not on Bandcamp, skipped: {offsite_text}." }
            }
            if !suggestions.is_empty() {
                h2 { class: "discover-empty-title",
                    if seeds.is_empty() { "Add seeds to find new music:" } else { "Add more seeds to find new music:" }
                }
                p { class: "discover-hint",
                    "Suggestions from your collection: “eti lisää” comments first, then the top of {genre}. “Add & search” adds one and reads its new releases into this queue."
                }
                div { "data-listen-suggestions": "",
                    CandidateList { items: suggestions, allow_add_all: false }
                }
            }
            p {
                a { href: "discover/{genre}/seeds", "data-to-seeds": "", "All suggestions, playlists and the watch list under Seeds →" }
            }
        }
    }
}
