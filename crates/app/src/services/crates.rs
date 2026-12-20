//! `CrateService`: crates (ADR 20261025-54, "Crates"), named lists of tracks
//! inside a genre, kept apart from the genre's seed queue, stored as events in
//! the same Discover log. This finds each item's playable source on Toni's
//! action, one item at a time, and holds the triage of what it found.
//!
//! A lookup outlives the page that started it, so each runs in `spawn_local`;
//! a caller that wants the result awaits a channel it may safely drop.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use futures::channel::oneshot;
use futures::future::{AbortHandle, Abortable, LocalBoxFuture};
use tgd_core::discover::crate_resolver::{CrateError, CrateResolver};
use tgd_core::discover::crates::{
    self as core_crates, Crate, CrateCandidate, CrateFilter, CrateItem, CrateItemState,
    CrateResolution, CrateStatus, CrateVerdict,
};
use tgd_core::discover::queue::shortlist_text;
use tgd_core::discover::state::{Decision, DiscoverEvent, Pass1, TrackState};
use tgd_core::time::{DateTimeOffset, parse_iso_date};

use crate::browser;
use crate::notify;
use crate::services::discover;
use crate::services::discover_api::CrateApi;
use crate::services::discover_features;
use crate::services::discover_store::{self, with_state};

/// Upper bound per track for "about N min left": a Discogs lookup (up to 5
/// requests, 2.6 s apart) and up to 4 Bandcamp pages plus 3 releases (2 s
/// apart), though most tracks need far fewer.
pub const WORST_SECONDS_PER_TRACK: usize = 30;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ItemProgress {
    pub busy: bool,
    pub message: Option<String>,
    pub error: Option<String>,
}

/// One line of the "Find all" report. `kind`: found, ambiguous, notfound, owned, error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindOutcome {
    pub name: String,
    pub kind: &'static str,
    pub text: String,
}

/// "Find all": sequential, with a count and the item it is on, stoppable.
#[derive(Clone, Debug, PartialEq)]
pub struct FindAllRun {
    pub crate_id: String,
    pub total: usize,
    pub done: usize,
    pub current: Option<String>,
    pub detail: Option<String>,
    pub message: Option<String>,
    pub running: bool,
    /// Calls to the server so far; each costs one to five store requests.
    pub lookups: usize,
    pub results: Vec<FindOutcome>,
    pub cancelled: bool,
}

#[derive(Default)]
struct Service {
    progress: HashMap<String, ItemProgress>,
    run: Option<FindAllRun>,
    in_flight: Option<AbortHandle>,
}

thread_local! {
    static SERVICE: RefCell<Service> = RefCell::new(Service::default());
}

/// A short borrow: never call JS or another service inside `f`.
fn with<R>(f: impl FnOnce(&mut Service) -> R) -> R {
    SERVICE.with(|s| f(&mut s.borrow_mut()))
}

fn changed() {
    notify::crates_changed();
}

/* ---------- reading ---------- */

#[must_use]
pub fn crates_of(genre: &str) -> Vec<Crate> {
    with_state(|s| s.crates_of(genre).into_iter().cloned().collect())
}

#[must_use]
pub fn get(id: &str) -> Option<Crate> {
    with_state(|s| s.crates.get(id).cloned())
}

/// The item with this key, as the log has it now.
#[must_use]
pub fn item(key: &str) -> Option<CrateItem> {
    let crate_id = core_crates::crate_of(Some(key))?.to_owned();
    with_state(|s| {
        s.crates
            .get(&crate_id)?
            .items
            .iter()
            .find(|i| i.key == key)
            .cloned()
    })
}

#[must_use]
pub fn progress_of(key: &str) -> ItemProgress {
    with(|s| s.progress.get(key).cloned().unwrap_or_default())
}

fn with_progress<R>(key: &str, f: impl FnOnce(&mut ItemProgress) -> R) -> R {
    with(|s| f(s.progress.entry(key.to_owned()).or_default()))
}

#[must_use]
pub fn run() -> Option<FindAllRun> {
    with(|s| s.run.clone())
}

#[must_use]
pub fn owns(item: &CrateItem) -> bool {
    discover::owned().owns(&item.artist, &core_crates::search_title(Some(&item.title)))
}

/// A SoundCloud find while SoundCloud is off counts as not found: kept in the log, not shown.
#[must_use]
pub fn state_of(item: &CrateItem) -> CrateItemState {
    if owns(item) {
        return CrateItemState::Owned;
    }
    match &item.resolution {
        Some(r) if r.status == CrateStatus::Found => {
            if r.source.as_deref() == Some("soundcloud") && !discover_features::sound_cloud() {
                CrateItemState::NotFound
            } else {
                CrateItemState::Found
            }
        }
        Some(r) if r.status == CrateStatus::Ambiguous => CrateItemState::Ambiguous,
        Some(_) => CrateItemState::NotFound,
        None => CrateItemState::Pending,
    }
}

/// What Toni made of an item by ear; Unheard until a verdict, and again after Undo.
#[must_use]
pub fn verdict_of(item: &CrateItem) -> CrateVerdict {
    with_state(|s| core_crates::verdict_of(s.tracks.get(&item.key)))
}

#[must_use]
pub fn track_of(item: &CrateItem) -> Option<TrackState> {
    with_state(|s| s.tracks.get(&item.key).cloned())
}

#[must_use]
pub fn matches(item: &CrateItem, filter: CrateFilter) -> bool {
    core_crates::filter_matches(filter, state_of(item), verdict_of(item))
}

/// Found, not owned and without a verdict, in list order. Never mixed with the genre's seed queue.
#[must_use]
pub fn queue(c: &Crate) -> Vec<CrateItem> {
    c.items
        .iter()
        .filter(|i| state_of(i) == CrateItemState::Found && verdict_of(i) == CrateVerdict::Unheard)
        .cloned()
        .collect()
}

/* ---------- crates ---------- */

fn clean_name(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn event(kind: &str) -> DiscoverEvent {
    DiscoverEvent::new(kind, DateTimeOffset::default())
}

/// Creates a crate; returns its id.
pub fn create(genre: &str, name: &str) -> String {
    let clean = clean_name(name);
    let suffix: String = (0..6)
        .map(|_| {
            let n = (js_sys::Math::random() * 16.0) as u32 % 16;
            char::from_digit(n, 16).unwrap_or('0')
        })
        .collect();
    let mut id = format!("{}-{suffix}", core_crates::slug(Some(&clean)));
    if id.starts_with('-') {
        id = format!("list{id}");
    }
    let mut e = event("crate-add");
    e.crate_id = Some(id.clone());
    e.name = Some(clean);
    e.genre = Some(genre.to_owned());
    discover_store::append(e);
    id
}

pub fn rename(crate_id: &str, name: &str) {
    if name.trim().is_empty() {
        return;
    }
    let mut e = event("crate-rename");
    e.crate_id = Some(crate_id.to_owned());
    e.name = Some(clean_name(name));
    discover_store::append(e);
}

pub fn delete(crate_id: &str) {
    let mut e = event("crate-remove");
    e.crate_id = Some(crate_id.to_owned());
    discover_store::append(e);
}

/// "Artist - Title", one per line. Returns (added, skipped); lines without a dash are skipped.
pub fn add_items(c: &Crate, text: &str) -> (usize, usize) {
    let Ok(re) = regex::Regex::new(r"^\s*(?P<artist>.+?)\s+[-–—]\s+(?P<title>.+?)\s*$") else {
        return (0, 0);
    };
    let (mut added, mut skipped) = (0, 0);
    let mut keys: Vec<String> = c.items.iter().map(|i| i.key.clone()).collect();
    let mut pos = c.items.iter().map(|i| i.pos + 1).max().unwrap_or(0);
    for line in text.split('\n').map(str::trim).filter(|l| !l.is_empty()) {
        let Some(m) = re.captures(line) else {
            skipped += 1;
            continue;
        };
        let artist = m.name("artist").map_or("", |x| x.as_str());
        let title = m.name("title").map_or("", |x| x.as_str());
        let key = core_crates::item_key(&c.id, artist, title);
        if keys.contains(&key) {
            skipped += 1;
            continue;
        }
        keys.push(key.clone());
        let mut e = event("crate-item");
        e.crate_id = Some(c.id.clone());
        e.track_key = Some(key);
        e.artist = Some(artist.to_owned());
        e.title = Some(title.to_owned());
        e.pos = Some(pos);
        pos += 1;
        discover_store::append(e);
        added += 1;
    }
    (added, skipped)
}

pub fn remove_item(item: &CrateItem) {
    let mut e = event("crate-item-remove");
    e.crate_id = Some(item.crate_id.clone());
    e.track_key = Some(item.key.clone());
    discover_store::append(e);
}

/* ---------- finding ---------- */

fn save(key: &str, resolution: Option<CrateResolution>) {
    let mut e = event("crate-resolve");
    e.track_key = Some(key.to_owned());
    e.clear = resolution.is_none().then_some(true);
    e.resolution = resolution;
    discover_store::append(e);
}

pub fn clear_resolution(key: &str) {
    save(key, None);
}

/// What the paste box takes: Bandcamp and Beatport, and SoundCloud only with its flag on.
#[must_use]
pub fn paste_hint() -> &'static str {
    if discover_features::sound_cloud() {
        "Paste a Bandcamp, Beatport or SoundCloud URL"
    } else {
        "Paste a Bandcamp or Beatport URL"
    }
}

/// How an item's lookup ended.
enum Ran {
    /// Done: a result was saved, or the error is on the row.
    Done,
    /// Busy already, or stopped.
    NotRun,
    /// A store's limit is spent (on the row too): "Find all" stops.
    Limit(String),
}

type Work = Box<
    dyn FnOnce(
        Rc<dyn Fn(&str)>,
    ) -> LocalBoxFuture<'static, Result<Option<CrateResolution>, CrateError>>,
>;

/// `RunAsync`: one item's lookup, with its progress on the row. Runs to the
/// end even when the caller goes away.
async fn run_item(
    key: String,
    work: Work,
    not_found: Option<&'static str>,
    cancellable: bool,
) -> Ran {
    let started = with_progress(&key, |p| {
        if p.busy {
            return false;
        }
        p.busy = true;
        p.error = None;
        p.message = Some("Starting…".to_owned());
        true
    });
    if !started {
        return Ran::NotRun;
    }
    changed();
    let (tx, rx) = oneshot::channel();
    let k = key.clone();
    let progress: Rc<dyn Fn(&str)> = Rc::new(move |m: &str| {
        with_progress(&k, |p| p.message = Some(m.to_owned()));
        changed();
    });
    let (handle, registration) = AbortHandle::new_pair();
    if cancellable {
        with(|s| s.in_flight = Some(handle));
    }
    let fut = Abortable::new(work(progress), registration);
    wasm_bindgen_futures::spawn_local(async move {
        let result = fut.await;
        let ran = match result {
            Err(_aborted) => {
                with_progress(&key, |p| p.error = Some("Stopped".to_owned()));
                Ran::NotRun
            }
            Ok(Ok(Some(r))) => {
                save(&key, Some(r));
                Ran::Done
            }
            Ok(Ok(None)) => {
                with_progress(&key, |p| {
                    p.error = Some(not_found.unwrap_or("Nothing found").to_owned());
                });
                Ran::Done
            }
            Ok(Err(CrateError::Limit(m))) => {
                with_progress(&key, |p| p.error = Some(m.clone()));
                Ran::Limit(m)
            }
            Ok(Err(CrateError::Api(e))) => {
                with_progress(&key, |p| p.error = Some(e.message));
                Ran::Done
            }
        };
        with(|s| {
            if cancellable {
                s.in_flight = None;
            }
            let p = s.progress.entry(key.clone()).or_default();
            p.busy = false;
            p.message = None;
        });
        changed();
        let _ = tx.send(ran);
    });
    rx.await.unwrap_or(Ran::NotRun)
}

/// Reports a lookup step ("Searching Discogs…").
type OnMessage = Rc<dyn Fn(&str)>;

fn resolve_work(item: CrateItem, on_message: Option<OnMessage>) -> Work {
    Box::new(move |progress: OnMessage| {
        Box::pin(async move {
            let api = CrateApi;
            let resolver = CrateResolver::new(&api);
            let mut cb = |m: &str| {
                if let Some(f) = &on_message {
                    f(m);
                }
                progress(m);
            };
            resolver.resolve(&item, &mut cb, None).await.map(Some)
        })
    })
}

/// The automatic lookup of one item.
pub fn find(key: &str, on_done: impl FnOnce() + 'static) {
    let Some(item) = item(key) else {
        return;
    };
    let key = key.to_owned();
    wasm_bindgen_futures::spawn_local(async move {
        let _ = run_item(key, resolve_work(item, None), None, false).await;
        on_done();
    });
}

/// "Find again": forget the result and look it up again.
pub fn find_again(key: &str) {
    clear_resolution(key);
    find(key, || {});
}

/// A URL Toni pasted onto an item.
pub fn paste(key: &str, url: &str, on_done: impl FnOnce() + 'static) {
    if url.trim().is_empty() {
        with_progress(key, |p| p.error = Some(format!("{} first", paste_hint())));
        changed();
        on_done();
        return;
    }
    let sound_cloud = discover_features::sound_cloud();
    if !sound_cloud && url.to_lowercase().contains("soundcloud.com") {
        with_progress(key, |p| p.error = Some(paste_hint().to_owned()));
        changed();
        on_done();
        return;
    }
    let Some(item) = item(key) else {
        on_done();
        return;
    };
    let beatport = item
        .resolution
        .as_ref()
        .and_then(|r| r.beatport_url.clone());
    let url = url.to_owned();
    let key = key.to_owned();
    let work: Work = Box::new(move |progress: Rc<dyn Fn(&str)>| {
        Box::pin(async move {
            let api = CrateApi;
            let resolver = CrateResolver::new(&api);
            let mut cb = |m: &str| progress(m);
            let mut r = resolver.from_url(&item, &url, &mut cb, sound_cloud).await?;
            // A Bandcamp page pasted onto a Beatport find keeps the Beatport link beside it.
            if r.beatport_url.is_none() && beatport.is_some() && r.status == CrateStatus::Found {
                r.beatport_url = beatport;
            }
            Ok(Some(r))
        })
    });
    wasm_bindgen_futures::spawn_local(async move {
        let _ = run_item(key, work, None, false).await;
        on_done();
    });
}

/// A Bandcamp link known without its track id (a shipped research result):
/// read that one page, by its URL, so the track plays in the player bar. Its
/// Beatport link and its origin stay. True when it can play now.
pub async fn complete(key: &str) -> bool {
    let Some(item) = item(key) else {
        return false;
    };
    if !core_crates::needs_reading(&item) {
        return true;
    }
    let Some(known) = item.resolution.clone() else {
        return false;
    };
    let Some(page) = known.page_url.clone() else {
        return false;
    };
    let work: Work = Box::new(move |progress: Rc<dyn Fn(&str)>| {
        Box::pin(async move {
            let api = CrateApi;
            let resolver = CrateResolver::new(&api);
            let mut cb = |m: &str| progress(m);
            let mut r = resolver.from_url(&item, &page, &mut cb, false).await?;
            r.via = known.via.clone();
            r.beatport_url = r.beatport_url.or(known.beatport_url.clone());
            r.message = r.message.or(known.message.clone());
            Ok(Some(r))
        })
    });
    let _ = run_item(key.to_owned(), work, None, false).await;
    self::item(key)
        .is_some_and(|i| !core_crates::needs_reading(&i) && state_of(&i) == CrateItemState::Found)
}

/// Toni picked a candidate of an ambiguous result.
pub fn pick(key: &str, candidate: CrateCandidate) {
    let Some(item) = item(key) else {
        return;
    };
    let work: Work = Box::new(move |progress: Rc<dyn Fn(&str)>| {
        Box::pin(async move {
            let api = CrateApi;
            let resolver = CrateResolver::new(&api);
            let mut cb = |m: &str| progress(m);
            resolver.pick(&item, &candidate, &mut cb).await.map(Some)
        })
    });
    let key = key.to_owned();
    wasm_bindgen_futures::spawn_local(async move {
        let _ = run_item(key, work, None, false).await;
    });
}

/// The SoundCloud fallback, on Toni's click for this one item.
pub fn try_sound_cloud(key: &str) {
    if !discover_features::sound_cloud() {
        return;
    }
    let Some(item) = item(key) else {
        return;
    };
    let work: Work = Box::new(move |progress: Rc<dyn Fn(&str)>| {
        Box::pin(async move {
            progress("Asking SoundCloud's oEmbed for the uploader's track…");
            let api = CrateApi;
            let resolver = CrateResolver::new(&api);
            let mut cb = |m: &str| progress(m);
            resolver.sound_cloud(&item, &mut cb).await
        })
    });
    let key = key.to_owned();
    wasm_bindgen_futures::spawn_local(async move {
        let _ = run_item(
            key,
            work,
            Some("Not on SoundCloud under the uploader's or the artist's name with this title. Paste its URL."),
            false,
        )
        .await;
    });
}

fn with_run(f: impl FnOnce(&mut FindAllRun)) {
    with(|s| {
        if let Some(r) = s.run.as_mut() {
            f(r);
        }
    });
}

/// Looks up every item not yet looked up, one at a time (the server spaces
/// the store requests). Owned tracks are skipped without a request. Says so
/// when there is nothing to do, never a silent no-op.
pub fn find_all(crate_id: &str) {
    if with(|s| s.run.as_ref().is_some_and(|r| r.running)) {
        return;
    }
    let Some(c) = get(crate_id) else {
        return;
    };
    let todo: Vec<CrateItem> = c
        .items
        .iter()
        .filter(|i| state_of(i) == CrateItemState::Pending)
        .cloned()
        .collect();
    let mut run = FindAllRun {
        crate_id: c.id.clone(),
        total: todo.len(),
        done: 0,
        current: None,
        detail: None,
        message: None,
        running: !todo.is_empty(),
        lookups: 0,
        results: Vec::new(),
        cancelled: false,
    };
    if todo.is_empty() {
        let owned = c
            .items
            .iter()
            .filter(|i| state_of(i) == CrateItemState::Owned)
            .count();
        run.message = Some(format!(
            "Nothing left to look up: all {} tracks have a result{}. Use Find again on a row to retry it.",
            c.items.len(),
            if owned > 0 {
                format!(" ({owned} already in your collection)")
            } else {
                String::new()
            }
        ));
        with(|s| s.run = Some(run));
        changed();
        return;
    }
    with(|s| s.run = Some(run));
    changed();
    wasm_bindgen_futures::spawn_local(async move {
        let mut limit: Option<String> = None;
        for item in todo {
            if with(|s| s.run.as_ref().is_some_and(|r| r.cancelled)) {
                break;
            }
            with_run(|r| {
                r.current = Some(format!("{} – {}", item.artist, item.title));
                r.detail = None;
            });
            changed();
            let on_message: Rc<dyn Fn(&str)> = Rc::new(|m: &str| {
                with_run(|r| {
                    r.detail = Some(m.to_owned());
                    r.lookups += 1;
                });
            });
            let key = item.key.clone();
            let ran = run_item(
                key.clone(),
                resolve_work(item, Some(on_message)),
                None,
                true,
            )
            .await;
            let outcome = self::item(&key).map(|i| outcome_of(&i));
            with_run(|r| {
                r.done += 1;
                if let Some(o) = outcome {
                    r.results.push(o);
                }
            });
            if let Ran::Limit(m) = ran {
                limit = Some(m);
                break;
            }
        }
        with_run(|r| {
            r.message = Some(match &limit {
                Some(m) => format!("Stopped after {} of {}: {m}", r.done, r.total),
                None if r.cancelled => format!("Stopped after {} of {}.", r.done, r.total),
                None => format!("Looked up {} of {}.", r.done, r.total),
            });
            r.running = false;
            r.current = None;
        });
        changed();
    });
}

pub fn stop_find_all() {
    let handle = with(|s| {
        if let Some(r) = s.run.as_mut() {
            r.cancelled = true;
        }
        s.in_flight.take()
    });
    if let Some(h) = handle {
        h.abort();
    }
    changed();
}

/// One line of the "Find all" report, in words.
#[must_use]
pub fn outcome_of(item: &CrateItem) -> FindOutcome {
    let name = format!("{} – {}", item.artist, item.title);
    let r = item.resolution.as_ref();
    let line = |kind: &'static str, text: String| FindOutcome {
        name: name.clone(),
        kind,
        text,
    };
    if let (Some(error), None) = (progress_of(&item.key).error, r) {
        return line("error", error);
    }
    match (state_of(item), r) {
        (CrateItemState::Owned, _) => line("owned", "already in your collection".to_owned()),
        (CrateItemState::Found, Some(r)) if r.source.as_deref() == Some("soundcloud") => {
            line("found", "on SoundCloud (plays in its widget)".to_owned())
        }
        (CrateItemState::Found, Some(r)) if r.source.as_deref() == Some("beatport") => {
            line("found", "on Beatport".to_owned())
        }
        (CrateItemState::Found, Some(r)) => {
            let parts: Vec<&str> = [r.label.as_deref(), r.release_title.as_deref()]
                .into_iter()
                .flatten()
                .filter(|x| !x.trim().is_empty())
                .collect();
            line(
                "found",
                format!(
                    "on Bandcamp: {}{}",
                    parts.join(" – "),
                    if r.via.as_deref() == Some("guess") {
                        " (checked guess)"
                    } else {
                        ""
                    }
                ),
            )
        }
        (CrateItemState::Ambiguous, Some(r)) => line(
            "ambiguous",
            r.message
                .clone()
                .unwrap_or_else(|| "more than one match: pick one".to_owned()),
        ),
        (CrateItemState::NotFound, _) => line("notfound", "not found yet".to_owned()),
        _ => line("error", "not looked up".to_owned()),
    }
}

/* ---------- listening ---------- */

/// A verdict, rating, decision, note or "bought" on a crate item.
pub fn judge(
    item: &CrateItem,
    pass1: Option<Pass1>,
    rating: Option<i32>,
    decision: Option<Decision>,
    note: Option<String>,
    bought: Option<bool>,
) {
    let r = item.resolution.as_ref();
    let mut e = event("track");
    e.track_key = Some(item.key.clone());
    e.artist = Some(
        r.and_then(|r| r.artist.clone())
            .unwrap_or_else(|| item.artist.clone()),
    );
    e.title = Some(
        r.and_then(|r| r.title.clone())
            .unwrap_or_else(|| item.title.clone()),
    );
    e.url = r.and_then(|r| r.page_url.clone());
    e.release_url = r.and_then(|r| {
        r.release_url
            .clone()
            .or_else(|| r.page_url.clone())
            .or_else(|| r.beatport_url.clone())
    });
    e.label = r.and_then(|r| r.label.clone());
    e.release_title = r.and_then(|r| r.release_title.clone());
    e.release_date = r
        .and_then(|r| r.released.as_deref())
        .and_then(parse_iso_date);
    // No genre: crate tracks stay out of the genre's own Shortlist.
    e.pass1 = pass1;
    e.rating = rating;
    e.decision = decision;
    e.note = note;
    e.bought = bought;
    discover_store::append(e);
}

/// A rating, decision or "bought" on a track of the crate's shortlist.
pub fn judge_track(
    key: &str,
    rating: Option<i32>,
    decision: Option<Decision>,
    bought: Option<bool>,
) {
    discover::judge_track(key, rating, decision, None, bought);
}

/// Undo: back to Unheard, so it is in "To hear" again (and off the buy list).
pub fn clear_verdict(key: &str) {
    let mut e = event("track");
    e.track_key = Some(key.to_owned());
    e.clear = Some(true);
    e.bought = Some(false);
    discover_store::append(e);
}

fn tracks_of(crate_id: &str) -> Vec<TrackState> {
    with_state(|s| {
        s.tracks
            .values()
            .filter(|t| core_crates::crate_of(Some(&t.key)) == Some(crate_id))
            .cloned()
            .collect()
    })
}

fn pass1_order(p: Option<Pass1>) -> u8 {
    match p {
        None => 0,
        Some(Pass1::Skip) => 1,
        Some(Pass1::Maybe) => 2,
        Some(Pass1::Like) => 3,
    }
}

#[must_use]
pub fn liked(crate_id: &str) -> Vec<TrackState> {
    let mut list: Vec<TrackState> = tracks_of(crate_id)
        .into_iter()
        .filter(|t| matches!(t.pass1, Some(Pass1::Like | Pass1::Maybe)) && t.decision.is_none())
        .collect();
    list.sort_by(|a, b| {
        pass1_order(a.pass1)
            .cmp(&pass1_order(b.pass1))
            .then(b.rating.unwrap_or(0).cmp(&a.rating.unwrap_or(0)))
    });
    list
}

#[must_use]
pub fn shortlist(crate_id: &str) -> Vec<TrackState> {
    let mut list: Vec<TrackState> = tracks_of(crate_id)
        .into_iter()
        .filter(|t| t.decision == Some(Decision::Buy) && !t.bought)
        .collect();
    list.sort_by(|a, b| {
        b.rating
            .unwrap_or(0)
            .cmp(&a.rating.unwrap_or(0))
            .then_with(|| {
                discover::cmp_ignore_case(
                    a.artist.as_deref().unwrap_or(""),
                    b.artist.as_deref().unwrap_or(""),
                )
            })
    });
    list
}

/// The shortlist as text for the clipboard.
#[must_use]
pub fn shortlist_links(tracks: &[TrackState]) -> String {
    shortlist_text(tracks)
}

/// `navigator.clipboard.writeText(text)`. False when the browser refused.
pub async fn copy_to_clipboard(text: &str) -> bool {
    let Some(window) = browser::window() else {
        return false;
    };
    let clipboard = js_sys::Reflect::get(&window, &"navigator".into())
        .and_then(|n| js_sys::Reflect::get(&n, &"clipboard".into()));
    let Ok(clipboard) = clipboard else {
        return false;
    };
    let write = js_sys::Reflect::get(&clipboard, &"writeText".into())
        .ok()
        .and_then(|f| wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(f).ok());
    let Some(write) = write else {
        return false;
    };
    let Ok(promise) = write.call1(&clipboard, &text.into()) else {
        return false;
    };
    let Ok(promise) = wasm_bindgen::JsCast::dyn_into::<js_sys::Promise>(promise) else {
        return false;
    };
    wasm_bindgen_futures::JsFuture::from(promise).await.is_ok()
}
