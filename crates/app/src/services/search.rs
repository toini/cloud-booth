//! The search page's state: what is typed, the index of the loaded collection, and the rows already looked up.
//!
//! What the user searches for stays on the device. It is kept in memory only, so that Back returns to the
//! results: never in the URL (a reload would send it to the server), in storage, in a log line or in a queue id
//! (the remote-control snapshot carries those).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use tgd_core::nml::{Collection, Track};
use tgd_core::search::Index;

use crate::browser::{Stopwatch, perf};
use crate::platform;
use crate::router;
use crate::services::drive::{self, DriveError};
use crate::services::player::{Row, SEARCH_QUEUE_PREFIX};

pub const PATH: &str = "/search";
pub const INPUT: &str = ".search-input";

#[derive(Default)]
struct State {
    query: String,
    index: Option<(Rc<Collection>, Rc<Index>)>,
    /// By the track's index in the collection. One row per track, however often it is found: the player tells
    /// rows apart by identity.
    rows: HashMap<usize, Row>,
    offers: u64,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    platform::check_ui_thread("search");
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// What was last searched for in this visit.
#[must_use]
pub fn query() -> String {
    with(|s| s.query.clone())
}

pub fn set_query(query: &str) {
    with(|s| query.clone_into(&mut s.query));
}

/// Opens an empty search, or goes to the box when the search page is open already.
pub fn open() {
    if router::parse(&router::current()) == router::Page::Search {
        platform::focus_selector(INPUT);
        return;
    }
    set_query("");
    router::navigate(PATH);
}

/// The collection's index, built the first time it is searched.
#[must_use]
pub fn index_of(collection: &Rc<Collection>) -> Rc<Index> {
    if let Some(index) = with(|s| {
        s.index
            .as_ref()
            .filter(|(c, _)| Rc::ptr_eq(c, collection))
            .map(|(_, i)| Rc::clone(i))
    }) {
        return index;
    }
    let watch = Stopwatch::start();
    let index = Rc::new(Index::of_collection(collection));
    perf(
        "search.index",
        watch,
        Some(&format!("{} tracks", collection.collection_track_count)),
    );
    with(|s| {
        s.index = Some((Rc::clone(collection), Rc::clone(&index)));
        s.rows.clear();
    });
    index
}

/// The row of a found track, once [`look_up`] has found its Drive file (or that it has none).
#[must_use]
pub fn row(track: usize) -> Option<Row> {
    with(|s| s.rows.get(&track).cloned())
}

/// Finds the Drive files of these tracks. Asks Drive only while its file index is not here yet.
pub async fn look_up(
    collection: &Rc<Collection>,
    tracks: &[usize],
    token: &str,
) -> Result<(), DriveError> {
    let missing: Vec<(usize, Track)> = with(|s| {
        tracks
            .iter()
            .filter(|t| !s.rows.contains_key(t))
            .filter_map(|&t| collection.track(t).map(|track| (t, track.clone())))
            .collect()
    });
    if missing.is_empty() {
        return Ok(());
    }
    let (ids, wanted): (Vec<usize>, Vec<Track>) = missing.into_iter().unzip();
    let found = drive::resolve_tracks(&wanted, token).await?;
    with(|s| {
        // Another collection came in meanwhile: these numbers mean other tracks there.
        if !s
            .index
            .as_ref()
            .is_some_and(|(c, _)| Rc::ptr_eq(c, collection))
        {
            return;
        }
        for (id, mut file) in ids.into_iter().zip(found) {
            file.ranking = collection.ranking_of(file.track.as_ref());
            file.release = collection.album_of(file.track.as_ref()).map(str::to_owned);
            s.rows.entry(id).or_insert_with(|| Rc::new(file));
        }
    });
    Ok(())
}

/// A queue id of its own for each set of results: with one id for all, typing on would replace the queue of the
/// result that is playing.
#[must_use]
pub fn next_queue_id() -> String {
    with(|s| {
        s.offers += 1;
        format!("{SEARCH_QUEUE_PREFIX}{}", s.offers)
    })
}

/// Signing out on Android loads no new page, and the next account is someone else's.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub fn forget() {
    with(|s| {
        s.query.clear();
        s.index = None;
        s.rows.clear();
    });
}

/// "/" and Ctrl or Cmd+K open the search, unless something is being typed. Installed once.
#[cfg(target_arch = "wasm32")]
pub fn install_shortcut() {
    use std::cell::Cell;
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;

    thread_local! {
        static INSTALLED: Cell<bool> = const { Cell::new(false) };
    }
    if INSTALLED.with(|i| i.replace(true)) {
        return;
    }
    let Some(document) = crate::browser::document() else {
        return;
    };
    let on_key =
        Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |e: web_sys::KeyboardEvent| {
            let typing = e
                .target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                .and_then(|t| {
                    t.closest("input, textarea, select, [contenteditable]")
                        .ok()
                        .flatten()
                })
                .is_some();
            let slash = e.key() == "/" && !e.ctrl_key() && !e.meta_key() && !e.alt_key() && !typing;
            let k = e.key().eq_ignore_ascii_case("k") && (e.ctrl_key() || e.meta_key());
            let signed_in = router::parse(&router::current()) != router::Page::Login;
            if (slash || k) && signed_in && !e.default_prevented() {
                e.prevent_default();
                open();
            }
        });
    let _ = document.add_event_listener_with_callback("keydown", on_key.as_ref().unchecked_ref());
    on_key.forget();
}
