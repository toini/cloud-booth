//! `CollectionService`: finds, downloads, parses and caches `collection.nml`.
//!
//! The collection is one large download shared by every page, so concurrent
//! callers await a single load. A reload when Traktor has not synced since the
//! last visit restores the parsed snapshot from IndexedDB instead of
//! downloading and parsing the XML again.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use futures::FutureExt;
use futures::future::{LocalBoxFuture, Shared};
use tgd_core::nml::{
    COLLECTION_FILE_NAME, Collection, CollectionSnapshot, PICKED_FILE_STORAGE_KEY,
    SNAPSHOT_CACHE_KEY, looks_like_nml, truncate,
};
use tgd_core::time::DateTimeOffset;

use crate::browser::{self, Stopwatch, perf};
use crate::notify;
use crate::services::drive::{self, DriveError, NamedFile};
use crate::services::{auth, cache, errors};

/// The id this app shipped with. Only a last guess: it 404'd once the file changed.
const LEGACY_COLLECTION_FILE_ID: &str = "1yqP8GXUb9qLV8gXRLpvKpyy7DDY7CqAC";

type Load = Shared<LocalBoxFuture<'static, Result<Rc<Collection>, DriveError>>>;

#[derive(Default)]
struct State {
    collection: Option<Rc<Collection>>,
    in_flight: Option<Load>,
    /// What the load is doing, for the page that waits for it.
    step: &'static str,
    resolved_file_id: Option<String>,
    last_synced_at: Option<DateTimeOffset>,
    last_added: Option<tgd_core::nml::Track>,
    candidates: Vec<NamedFile>,
    /// This load downloaded a file worth caching once it parses.
    to_cache: Option<(String, DateTimeOffset)>,
    /// The cache had this very file: the fetch then returns no text.
    cached: Option<CollectionSnapshot>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    crate::platform::check_ui_thread("collection");
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// What the load in progress is doing.
#[must_use]
pub fn loading_step() -> &'static str {
    match with(|s| s.step) {
        "" => "Loading your collection…",
        step => step,
    }
}

fn set_step(step: &'static str) {
    with(|s| s.step = step);
    notify::collection_changed();
}

/// Drops the collection and has every component that shows it load it again.
pub fn reload() {
    invalidate();
    notify::collection_reload();
}

/// The Drive file id actually used for the last successful load.
#[must_use]
pub fn resolved_file_id() -> Option<String> {
    with(|s| s.resolved_file_id.clone())
}

/// When Drive last received a new collection.nml, i.e. Traktor's last sync.
#[must_use]
pub fn last_synced_at() -> Option<DateTimeOffset> {
    with(|s| s.last_synced_at)
}

/// The most recently imported track in the whole collection.
#[must_use]
pub fn last_added() -> Option<tgd_core::nml::Track> {
    with(|s| s.last_added.clone())
}

/// The collection if it has loaded, without starting a load.
#[must_use]
pub fn loaded() -> Option<Rc<Collection>> {
    with(|s| s.collection.clone())
}

pub async fn get_collection() -> Result<Rc<Collection>, DriveError> {
    let task = with(|s| {
        if let Some(c) = &s.collection {
            return Err(Rc::clone(c));
        }
        Ok(s.in_flight
            .get_or_insert_with(|| load().boxed_local().shared())
            .clone())
    });
    match task {
        Err(ready) => Ok(ready),
        Ok(task) => task.await,
    }
}

async fn load() -> Result<Rc<Collection>, DriveError> {
    let result = load_inner().await;
    with(|s| s.in_flight = None);
    notify::collection_changed();
    result
}

async fn load_inner() -> Result<Rc<Collection>, DriveError> {
    let token = auth::get_token()
        .await
        .ok_or_else(|| DriveError::Auth("No access token — sign in again.".to_owned()))?;

    set_step("Reading your Drive…");
    // The file index does not depend on the collection: load it alongside.
    drive::start_index(&token);

    let fetch_watch = Stopwatch::start();
    with(|s| {
        s.to_cache = None;
        s.cached = None;
    });
    let content = fetch_collection_text(&token).await?;

    let collection = if let Some(snapshot) = with(|s| s.cached.take()) {
        // Traktor has not synced since the last visit: no download, no XML.
        let watch = Stopwatch::start();
        let c = snapshot.restore();
        perf(
            "nml.restore",
            watch,
            Some(&format!("{} tracks", c.tracks.len())),
        );
        c
    } else {
        perf(
            "nml.fetch",
            fetch_watch,
            Some(&format!("{} chars", content.encode_utf16().count())),
        );
        let watch = Stopwatch::start();
        // A JSON error body fed to the XML parser used to blank the page.
        if !looks_like_nml(&content) {
            return Err(DriveError::Request(format!(
                "{COLLECTION_FILE_NAME} (id {}) is not Traktor XML. First bytes: {}",
                resolved_file_id().unwrap_or_default(),
                truncate(&content, 200)
            )));
        }
        let c = Collection::parse(&content).map_err(|e| DriveError::Request(e.to_string()))?;
        perf(
            "nml.parse",
            watch,
            Some(&format!("{} tracks", c.tracks.len())),
        );
        // Only once it parsed: a cached file that cannot be read would fail
        // every load after this one too.
        if let Some((file_id, modified)) = with(|s| s.to_cache.take()) {
            let snapshot = CollectionSnapshot::capture(&file_id, modified, &c);
            crate::platform::spawn(write_cache(snapshot));
        }
        c
    };

    let collection = Rc::new(collection);
    with(|s| {
        s.last_added = collection.last_added().cloned();
        s.collection = Some(Rc::clone(&collection));
    });
    Ok(collection)
}

async fn fetch_collection_text(token: &str) -> Result<String, DriveError> {
    // 1. A file the user explicitly picked always wins. Its modifiedTime says
    //    whether the copy from the last visit is still current.
    if let Some(pinned) = browser::local_get(PICKED_FILE_STORAGE_KEY).filter(|p| !p.is_empty()) {
        let meta = drive::get_metadata(&pinned, token).await?;
        let modified = meta.and_then(|m| m.modified_time);
        if let Some(m) = modified
            && read_cache(&pinned, m).await
        {
            with(|s| {
                s.resolved_file_id = Some(pinned.clone());
                s.last_synced_at = Some(m);
            });
            return Ok(String::new());
        }
        if let Some(text) = try_fetch(&pinned, token, modified).await? {
            return Ok(text);
        }
    }

    // 2. Otherwise resolve fresh, every time: reusing a cached id is how the app
    //    stayed on a Traktor 4.4.1 collection after an upgrade to 4.5.1.
    let candidates = drive::find_files_named(COLLECTION_FILE_NAME, token).await?;
    with(|s| s.candidates.clone_from(&candidates));

    if let Some(chosen) = candidates.first() {
        if candidates.len() > 1 {
            // The runner-up goes in the summary: when the pick is wrong, "why not
            // that other one" is the whole question.
            let runner_up = &candidates[1];
            let unresolved = candidates
                .iter()
                .filter(|c| c.folder_name.is_none())
                .count();
            let mut summary = format!(
                "Found {} collection.nml files — using {} · next best: {}",
                candidates.len(),
                chosen.describe(),
                runner_up.describe()
            );
            if unresolved > 0 {
                summary.push_str(&format!(" · {unresolved} could not be placed in a folder"));
            }
            summary.push_str(". Pick a different one below if that is wrong.");
            let detail = candidates
                .iter()
                .enumerate()
                .map(|(i, c)| format!("{} {}", if i == 0 { "->" } else { "  " }, c.describe()))
                .collect::<Vec<_>>()
                .join("\n");
            errors::info(&summary, Some(detail));
        }

        with(|s| {
            s.resolved_file_id = Some(chosen.id.clone());
            s.last_synced_at = chosen.modified_time;
        });
        if let Some(m) = chosen.modified_time
            && read_cache(&chosen.id, m).await
        {
            return Ok(String::new());
        }
        set_step("Downloading your collection…");
        let content = drive::download_text(&chosen.id, token).await?;
        if let Some(m) = chosen.modified_time {
            with(|s| s.to_cache = Some((chosen.id.clone(), m)));
        }
        return Ok(content);
    }

    // 3. Nothing found by name: the id this app shipped with.
    if let Some(text) = try_fetch(LEGACY_COLLECTION_FILE_ID, token, None).await? {
        let synced = drive::get_metadata(LEGACY_COLLECTION_FILE_ID, token)
            .await?
            .and_then(|m| m.modified_time);
        with(|s| s.last_synced_at = synced);
        return Ok(text);
    }

    Err(DriveError::Request(format!(
        "No file named {COLLECTION_FILE_NAME} found in this Drive account. \
         Check you signed in with the account that holds the Traktor collection."
    )))
}

async fn try_fetch(
    file_id: &str,
    token: &str,
    modified: Option<DateTimeOffset>,
) -> Result<Option<String>, DriveError> {
    set_step("Downloading your collection…");
    match drive::download_text(file_id, token).await {
        Ok(content) => {
            with(|s| {
                s.resolved_file_id = Some(file_id.to_owned());
                s.last_synced_at = modified;
                if let Some(m) = modified {
                    s.to_cache = Some((file_id.to_owned(), m));
                }
            });
            Ok(Some(content))
        }
        // 404 / gone: fall through to discovery. A dead token cannot be fixed by searching.
        Err(DriveError::Request(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

async fn read_cache(file_id: &str, modified: DateTimeOffset) -> bool {
    let watch = Stopwatch::start();
    let Some(bytes) = cache::get_bytes(SNAPSHOT_CACHE_KEY)
        .await
        .filter(|b| !b.is_empty())
    else {
        return false;
    };
    let snapshot = CollectionSnapshot::from_utf8(&bytes);
    let hit = snapshot
        .as_ref()
        .is_some_and(|s| s.is_of(file_id, modified));
    perf(
        "nml.cache",
        watch,
        Some(&format!(
            "{}, {} KB",
            if hit { "hit" } else { "miss" },
            bytes.len() / 1024
        )),
    );
    if hit {
        with(|s| s.cached = snapshot);
    }
    hit
}

async fn write_cache(snapshot: CollectionSnapshot) {
    // Later, not now: serializing takes the one thread, which is rendering the
    // page the user is waiting for.
    browser::sleep(Duration::from_secs(2)).await;
    let watch = Stopwatch::start();
    let bytes = snapshot.to_utf8();
    let stored = cache::set_bytes(SNAPSHOT_CACHE_KEY, &bytes).await;
    perf(
        "nml.cache.write",
        watch,
        Some(&format!(
            "{} KB{}",
            bytes.len() / 1024,
            if stored { "" } else { ", not stored" }
        )),
    );
}

/// Pins a specific collection.nml: the heuristic is a guess.
pub fn use_file_id(file_id: &str) {
    browser::local_set(PICKED_FILE_STORAGE_KEY, file_id);
    with(|s| s.resolved_file_id = Some(file_id.to_owned()));
    invalidate();
}

/// Every collection.nml, so the user can choose.
pub async fn list_candidates() -> Result<Vec<NamedFile>, DriveError> {
    let known = with(|s| s.candidates.clone());
    if !known.is_empty() {
        return Ok(known);
    }
    let Some(token) = auth::get_token().await else {
        return Ok(Vec::new());
    };
    let found = drive::find_files_named(COLLECTION_FILE_NAME, &token).await?;
    with(|s| s.candidates.clone_from(&found));
    Ok(found)
}

pub fn invalidate() {
    with(|s| {
        s.collection = None;
        s.in_flight = None;
        s.step = "";
    });
}
