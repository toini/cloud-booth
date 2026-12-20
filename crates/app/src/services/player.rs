//! `PlayerService`: owns the app's one audio element (through `player.js`) and
//! "what plays next".
//!
//! Components ask this to play; they never hold an audio element, so two tracks
//! playing at once cannot happen. A playlist page *offers* its rows in table
//! order; the player adopts them as its queue when one of them is played, and
//! keeps that queue when the page goes away, so browsing never stops the music
//! (ADR 20261018-63 §5.1). Continuous play and gig preview advance through it
//! (ADR 20261018-47 §3–4).
//!
//! Wave 1 of the port: the Cast and remote-control routing of the .NET service
//! (`CastService`, `RemoteService`) is not here yet; this always drives the
//! local element.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use tgd_core::models::cue_markers::preview_range;
use tgd_core::models::{FileEntry, PreviewRange};
use wasm_bindgen::JsValue;

use crate::browser;
use crate::js::{self, DotNetRef};
use crate::notify;
use crate::services::drive_audio;
use crate::services::{auth, errors};

const CONTINUOUS_PLAY_KEY: &str = "player:continuous-play";

/// Gig preview gives up after this many tracks fail in a row.
const MAX_CONSECUTIVE_FAILURES: u32 = 3;

/// How long "Preview stopped: …" stays in the player bar.
const STOPPED_REASON_SHOWN_FOR: Duration = Duration::from_secs(8);

/// A playlist row. Compared by identity (`Rc::ptr_eq`): a playlist can list
/// the same Drive file twice, and only the copy that was played is "current".
pub type Row = Rc<FileEntry>;

/// A row as a component property: equal only to the very same row.
#[derive(Clone, Debug)]
pub struct RowRef(pub Row);

impl PartialEq for RowRef {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackState {
    Idle,
    Loading,
    Playing,
    Paused,
    Error,
    Unauthorized,
}

/// The local track's bytes: "stream", "downloading" (with `fraction` of it
/// here) or "cached"; `network` is "", "buffering" or "reconnecting".
#[derive(Clone, Debug, PartialEq)]
pub struct BufferStatus {
    pub state: String,
    pub fraction: f64,
    pub next_ready: bool,
    pub network: String,
}

impl Default for BufferStatus {
    fn default() -> Self {
        Self {
            state: "none".to_owned(),
            fraction: 0.0,
            next_ready: false,
            network: String::new(),
        }
    }
}

struct State {
    module_ready: bool,
    local_file_id: Option<String>,
    local_state: PlaybackState,
    local_time: f64,
    local_duration: f64,

    queue: Vec<Row>,
    queue_playlist: Option<String>,
    offer: Vec<Row>,
    offer_playlist: Option<String>,
    last_index: isize,
    advancing: bool,
    consecutive_failures: u32,
    preferences_loaded: bool,
    /// Whether the loaded track was started at its preview start in this preview.
    preview_start_applied: bool,
    /// The row a play is still fetching a token for.
    requested: Option<Row>,
    play_generation: u64,

    title: Option<String>,
    file: Option<Row>,
    is_wav: bool,
    continuous: bool,
    preview: bool,
    range: Option<PreviewRange>,
    current_url: Option<String>,
    start_after_sign_in: Option<Row>,
    buffer: BufferStatus,
    /// Playing for real (not just showing a restored track), so a queue change
    /// re-plans what to download.
    prefetching: bool,
    preview_stopped_reason: Option<String>,
    stopped_reason_generation: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            module_ready: false,
            local_file_id: None,
            local_state: PlaybackState::Idle,
            local_time: 0.0,
            local_duration: 0.0,
            queue: Vec::new(),
            queue_playlist: None,
            offer: Vec::new(),
            offer_playlist: None,
            last_index: -1,
            advancing: false,
            consecutive_failures: 0,
            preferences_loaded: false,
            preview_start_applied: false,
            requested: None,
            play_generation: 0,
            title: None,
            file: None,
            is_wav: false,
            continuous: false,
            preview: false,
            range: None,
            current_url: None,
            start_after_sign_in: None,
            buffer: BufferStatus::default(),
            prefetching: false,
            preview_stopped_reason: None,
            stopped_reason_generation: 0,
        }
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    static CALLBACKS: RefCell<Option<DotNetRef>> = const { RefCell::new(None) };
}

/// Every access is a short borrow that ends before any JS call, because JS
/// calls back into this module.
fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn changed() {
    notify::player_changed();
    crate::services::memory::on_player_changed();
}

fn index_in(rows: &[Row], file: &Row) -> isize {
    // By identity first: the same Drive file can sit in a playlist twice.
    let found = rows.iter().position(|r| Rc::ptr_eq(r, file)).or_else(|| {
        rows.iter()
            .position(|r| r.drive_file_id == file.drive_file_id)
    });
    found.map_or(-1, |i| isize::try_from(i).unwrap_or(-1))
}

fn contains(rows: &[Row], file: &Row) -> bool {
    rows.iter().any(|r| Rc::ptr_eq(r, file))
}

fn at(rows: &[Row], i: isize) -> Option<Row> {
    usize::try_from(i).ok().and_then(|i| rows.get(i)).cloned()
}

/* ---------- what the UI reads ---------- */

#[must_use]
pub fn current_file_id() -> Option<String> {
    with(|s| s.local_file_id.clone())
}

#[must_use]
pub fn state() -> PlaybackState {
    with(|s| s.local_state)
}

#[must_use]
pub fn current_time() -> f64 {
    with(|s| s.local_time)
}

#[must_use]
pub fn duration() -> f64 {
    with(|s| s.local_duration)
}

#[must_use]
pub fn current_title() -> Option<String> {
    with(|s| s.title.clone())
}

/// The proxy URL for the loaded file. No token in it: auth.js keeps the
/// current one in a cookie.
#[must_use]
pub fn current_url() -> Option<String> {
    with(|s| s.current_url.clone())
}

/// Playback stopped because the token ran out and could not be renewed
/// without the user; the player bar offers a one-click sign-in.
#[must_use]
pub fn needs_sign_in() -> bool {
    with(|s| s.local_state == PlaybackState::Unauthorized)
}

/// The playlist row that is loaded, for its cues and format.
#[must_use]
pub fn current_file() -> Option<Row> {
    with(|s| s.file.clone())
}

#[must_use]
pub fn current_is_wav() -> bool {
    with(|s| s.is_wav)
}

#[must_use]
pub fn continuous_play() -> bool {
    with(|s| s.continuous)
}

#[must_use]
pub fn preview_active() -> bool {
    with(|s| s.preview)
}

/// How the local track is held, or `None` with nothing loaded.
#[must_use]
pub fn buffer() -> Option<BufferStatus> {
    with(|s| {
        (s.local_file_id.is_some() && s.file.as_ref().is_none_or(|f| f.external.is_none()))
            .then(|| s.buffer.clone())
    })
}

/// The range the current track plays in gig preview; `None` outside it.
#[must_use]
pub fn current_range() -> Option<PreviewRange> {
    with(|s| s.range.clone())
}

/// 1-based position of the current track in the queue, 0 when not in it.
#[must_use]
pub fn queue_position() -> isize {
    with(|s| s.file.as_ref().map_or(0, |f| index_in(&s.queue, f) + 1))
}

#[must_use]
pub fn queue_count() -> usize {
    with(|s| s.queue.len())
}

#[must_use]
pub fn has_queue() -> bool {
    queue_count() > 0
}

#[must_use]
pub fn preview_stopped_reason() -> Option<String> {
    with(|s| s.preview_stopped_reason.clone())
}

/// Whether `row` is the loaded track's row. Of the queue's rows only the one
/// that was played counts; a row outside the queue counts by its file.
#[must_use]
pub fn is_current_row(row: &Row) -> bool {
    with(|s| {
        if row.drive_file_id.is_empty() || s.local_file_id.as_deref() != Some(&row.drive_file_id) {
            return false;
        }
        match &s.file {
            Some(f) if f.drive_file_id == row.drive_file_id => {
                Rc::ptr_eq(f, row) || !contains(&s.queue, row)
            }
            _ => true,
        }
    })
}

#[must_use]
pub fn is_playing(row: &Row) -> bool {
    is_current_row(row) && state() == PlaybackState::Playing
}

#[must_use]
pub fn is_loading(row: &Row) -> bool {
    is_current_row(row) && state() == PlaybackState::Loading
}

/// Where "Preview set" would start on the playlist page that is showing: the
/// loaded track when it is one of its rows, otherwise its first playable row.
#[must_use]
pub fn preview_start_entry() -> Option<Row> {
    with(|s| {
        let rows = if s.offer_playlist.is_some() {
            &s.offer
        } else {
            &s.queue
        };
        current_entry_in(s, rows).or_else(|| rows.first().cloned())
    })
}

fn current_entry_in(s: &State, rows: &[Row]) -> Option<Row> {
    let file = s.file.as_ref()?;
    if s.local_file_id.as_deref() != Some(&file.drive_file_id) {
        return None;
    }
    at(rows, index_in(rows, file))
}

/* ---------- player.js ---------- */

fn ensure_module() {
    if with(|s| s.module_ready) {
        return;
    }
    let callbacks = DotNetRef::new(|name, args| match name {
        "OnProgress" => on_progress(js::arg_f64(args, 0), js::arg_f64(args, 1)),
        "OnPlaybackStateChanged" => {
            on_playback_state_changed(
                &js::arg_string(args, 0).unwrap_or_default(),
                js::arg_string(args, 1),
            );
        }
        "OnBufferChanged" => on_buffer_changed(
            js::arg_string(args, 0).unwrap_or_default(),
            js::arg_f64(args, 1),
            js::arg_bool(args, 2),
            js::arg_string(args, 3),
        ),
        _ => {}
    });
    js::player_init(callbacks.value());
    CALLBACKS.with(|c| *c.borrow_mut() = Some(callbacks));
    with(|s| s.module_ready = true);
}

fn module_ready() -> bool {
    with(|s| s.module_ready)
}

/// The underlying media element, so the waveform attaches to it rather than
/// loading a second copy of a 1-2 GB file.
#[must_use]
pub fn media_element() -> JsValue {
    ensure_module();
    js::player_element()
}

/* ---------- queue and modes ---------- */

/// A playlist page's rows in table order, offered on load and every re-sort.
/// Adopted as the queue when they are its own playlist (a re-sort), when
/// nothing is loaded that they would displace, or when one is played.
pub fn offer_queue(playlist_uuid: &str, rows_in_table_order: &[Row]) {
    let adopt = with(|s| {
        s.offer = rows_in_table_order
            .iter()
            .filter(|f| !f.drive_file_id.is_empty())
            .cloned()
            .collect();
        s.offer_playlist = Some(playlist_uuid.to_owned());
        let loaded = s.local_file_id.clone();
        s.queue_playlist.as_deref() == Some(playlist_uuid)
            || loaded.is_none()
            // A track cued by PlaybackMemory has no queue until its playlist loads.
            || (s.queue.is_empty()
                && s.offer
                    .iter()
                    .any(|f| Some(&f.drive_file_id) == loaded.as_ref()))
    });
    if adopt {
        adopt_offer(None);
    } else {
        changed();
    }
}

/// The page went away. The queue it may have given the player stays.
pub fn withdraw_offer(playlist_uuid: &str) {
    with(|s| {
        if s.offer_playlist.as_deref() != Some(playlist_uuid) {
            return;
        }
        s.offer.clear();
        s.offer_playlist = None;
    });
}

/// `picked`: the row being played, if that is why the offer is adopted.
fn adopt_offer(picked: Option<&Row>) {
    let mut end_preview = false;
    let replan = with(|s| {
        let offer_playlist = s.offer_playlist.clone()?;
        let current = s.file.as_ref().map_or(-1, |f| index_in(&s.queue, f));
        if current >= 0 {
            s.last_index = current;
        }
        // Gig preview walks one playlist; another one taking over ends it.
        if s.preview
            && s.queue_playlist.is_some()
            && s.queue_playlist.as_deref() != Some(offer_playlist.as_str())
        {
            end_preview = true;
        }
        let same_playlist = s.queue_playlist.as_deref() == Some(offer_playlist.as_str());
        s.queue = s.offer.clone();
        s.queue_playlist = Some(offer_playlist);

        let loaded = s.local_file_id.clone();
        match (&s.file, &loaded) {
            (None, Some(loaded)) => {
                s.file = s.queue.iter().find(|f| &f.drive_file_id == loaded).cloned();
            }
            (Some(file), _) if !contains(&s.queue, file) => {
                let file = Rc::clone(file);
                s.file = Some(match picked {
                    Some(p) if p.drive_file_id == file.drive_file_id => Rc::clone(p),
                    _ => row_for(s, &file, same_playlist.then_some(file.playlist_index))
                        .unwrap_or(file),
                });
            }
            _ => {}
        }
        // A re-sort moves the current row; remember where it now sits.
        if let Some(f) = &s.file {
            let moved = index_in(&s.queue, f);
            if moved >= 0 {
                s.last_index = moved;
            }
        }
        Some(s.prefetching)
    });
    let Some(replan) = replan else { return };
    if end_preview {
        end_preview_because("another playlist started");
    }
    if replan {
        plan_prefetch();
    }
    changed();
}

/// The queue's row for the loaded track once the page rebuilt its rows: the
/// copy at the same playlist position, otherwise its first copy.
fn row_for(s: &State, file: &Row, playlist_index: Option<i32>) -> Option<Row> {
    let copies: Vec<&Row> = s
        .queue
        .iter()
        .filter(|f| f.drive_file_id == file.drive_file_id)
        .collect();
    copies
        .iter()
        .find(|f| Some(f.playlist_index) == playlist_index)
        .or(copies.first())
        .map(|r| Rc::clone(r))
}

/// Playing a row of the offered playlist makes it the queue.
fn adopt_offer_for(file: &Row) {
    let adopt = with(|s| {
        s.offer_playlist.is_some()
            && s.offer_playlist != s.queue_playlist
            && contains(&s.offer, file)
    });
    if adopt {
        adopt_offer(Some(file));
    }
}

/* ---------- whole-file download ---------- */

/// The audio element's URL for a row: Drive through our proxy, or a store stream.
fn url_for(file: &FileEntry) -> String {
    file.external.as_ref().map_or_else(
        || drive_audio::url_for(&file.drive_file_id),
        |e| e.stream_url.clone(),
    )
}

fn prefetch_item(
    id: &str,
    bytes: Option<i64>,
    url: Option<String>,
    start: Option<f64>,
    stream: bool,
) -> JsValue {
    js::object(&[
        ("id", JsValue::from_str(id)),
        (
            "bytes",
            bytes.map_or(JsValue::NULL, |b| JsValue::from_f64(b as f64)),
        ),
        ("url", url.map_or(JsValue::NULL, |u| JsValue::from_str(&u))),
        ("start", js::opt_f64(start)),
        ("stream", JsValue::from_bool(stream)),
    ])
}

/// Tells player.js which files to download whole: the loaded track, then the
/// one Next (or continuous play, or gig preview) would start.
fn plan_prefetch() {
    let plan = with(|s| {
        let local = s.local_file_id.clone()?;
        if !s.module_ready {
            return None;
        }
        s.prefetching = true;
        let loaded = s
            .file
            .as_ref()
            .filter(|f| f.drive_file_id == local)
            .cloned();
        let current = prefetch_item(
            &local,
            loaded.as_deref().and_then(drive_audio::estimated_bytes),
            None,
            None,
            loaded.as_ref().is_some_and(|f| !f.can_cache()),
        );
        let next = next_entry(s).map_or(JsValue::NULL, |n| {
            let start = if s.preview {
                preview_range(n.track.as_ref(), n.playtime_float().unwrap_or(0.0)).start
            } else {
                0.0
            };
            prefetch_item(
                &n.drive_file_id,
                drive_audio::estimated_bytes(&n),
                Some(url_for(&n)),
                Some(start),
                !n.can_cache(),
            )
        });
        Some((current, next))
    });
    if let Some((current, next)) = plan {
        // Failing that, playback goes on streaming.
        let _ = js::player_plan(current, next);
    }
}

/// The queue row after the loaded one, or `None` at the end.
fn next_entry(s: &State) -> Option<Row> {
    let file = s.file.as_ref()?;
    if s.local_file_id.as_deref() != Some(&file.drive_file_id) {
        return None;
    }
    let i = index_in(&s.queue, file);
    if i < 0 {
        return None;
    }
    at(&s.queue, i + 1)
}

fn on_buffer_changed(state: String, fraction: f64, next_ready: bool, network: Option<String>) {
    with(|s| {
        s.buffer = BufferStatus {
            state,
            fraction: if fraction.is_nan() {
                0.0
            } else {
                fraction.clamp(0.0, 1.0)
            },
            next_ready,
            network: network.unwrap_or_default(),
        };
    });
    changed();
}

/* ---------- preferences and preview ---------- */

pub fn load_preferences() {
    let first = with(|s| !std::mem::replace(&mut s.preferences_loaded, true));
    if !first {
        return;
    }
    let on = browser::local_get(CONTINUOUS_PLAY_KEY).as_deref() == Some("1");
    with(|s| s.continuous = on);
    changed();
}

pub fn set_continuous_play(on: bool) {
    with(|s| s.continuous = on);
    changed();
    browser::local_set(CONTINUOUS_PLAY_KEY, if on { "1" } else { "0" });
}

/// Starts gig preview at [`preview_start_entry`], from its load cue, with the
/// showing playlist as the queue.
pub async fn start_preview() {
    let Some(start) = preview_start_entry() else {
        return;
    };
    if with(|s| s.offer_playlist.is_some()) {
        adopt_offer(None);
    }
    with(|s| {
        s.preview = true;
        s.preview_stopped_reason = None;
        s.consecutive_failures = 0;
    });
    changed();
    play_entry(start).await;
}

/// Leaves preview mode (the stop button); the track plays on, unbounded.
pub fn stop_preview() {
    with(|s| s.preview_stopped_reason = None);
    leave_preview();
}

/// Leaves preview mode for a reason the player bar shows for a few seconds.
fn end_preview_because(reason: &str) {
    browser::log(&format!("[PlayerService] gig preview stopped: {reason}"));
    let generation = with(|s| {
        s.preview_stopped_reason = Some(reason.to_owned());
        s.stopped_reason_generation += 1;
        s.stopped_reason_generation
    });
    leave_preview();
    wasm_bindgen_futures::spawn_local(async move {
        browser::sleep(STOPPED_REASON_SHOWN_FOR).await;
        let cleared = with(|s| {
            if generation != s.stopped_reason_generation || s.preview_stopped_reason.is_none() {
                return false;
            }
            s.preview_stopped_reason = None;
            true
        });
        if cleared {
            changed();
        }
    });
}

fn leave_preview() {
    with(|s| {
        s.preview = false;
        s.range = None;
    });
    if module_ready() {
        let _ = js::player_set_bounds(JsValue::NULL);
    }
    changed();
}

/* ---------- stepping ---------- */

pub async fn next() {
    step(1).await;
}

pub async fn previous() {
    step(-1).await;
}

async fn step(direction: isize) {
    let target = with(|s| {
        if s.queue.is_empty() {
            return Err(());
        }
        let from = s.requested.clone().or_else(|| s.file.clone());
        let mut index = from.as_ref().map_or(-1, |f| index_in(&s.queue, f));
        // The current row left the queue (or never was in it): continue from
        // where it last was rather than jumping back to the top.
        if index < 0 {
            index = if direction > 0 {
                s.last_index
            } else {
                s.last_index + 1
            };
        }
        let target = index + direction;
        match at(&s.queue, target) {
            Some(row) => Ok(Some(row)),
            None => Ok(None),
        }
    });
    match target {
        Err(()) => {}
        Ok(Some(row)) => play_entry(row).await,
        Ok(None) => {
            // End of the list: stop, leaving the last track loaded and paused.
            if direction > 0 && preview_active() {
                end_preview_because("end of the playlist");
                pause();
            }
        }
    }
}

/// One advance per end-of-track, however many ticks report it.
fn advance() {
    if with(|s| std::mem::replace(&mut s.advancing, true)) {
        return;
    }
    wasm_bindgen_futures::spawn_local(async {
        next().await;
        with(|s| s.advancing = false);
    });
}

/* ---------- playback ---------- */

/// A row's play button.
pub async fn toggle(file: Row) {
    adopt_offer_for(&file);

    // Another row of the same file (a playlist that lists it twice) is a
    // different pick, not a pause: it restarts from that row.
    let (other_row, loaded_here) = with(|s| {
        let other = s
            .file
            .as_ref()
            .is_some_and(|f| f.drive_file_id == file.drive_file_id && !Rc::ptr_eq(f, &file))
            && contains(&s.queue, &file);
        (other, s.local_file_id.clone())
    });
    if loaded_here.as_deref() != Some(&file.drive_file_id) || other_row {
        play_entry(file).await;
        return;
    }

    if needs_sign_in() {
        sign_in_to_continue().await;
        return;
    }

    ensure_module();
    if matches!(state(), PlaybackState::Playing | PlaybackState::Loading) {
        let _ = js::player_pause();
        return;
    }
    resume_local().await;
}

/// Resumes the loaded track. In gig preview the end bound is passed again, so
/// a pause never disarms it; a position before the load cue on a track whose
/// preview start was never applied starts from the load cue instead (ADR
/// 20261018-47 §4).
async fn resume_local() {
    let Some((file_id, url)) = with(|s| s.local_file_id.clone().zip(s.current_url.clone())) else {
        return;
    };
    auth::sync_proxy_cookie().await;
    // A restored track starts downloading when it is played, not on page load.
    plan_prefetch();

    let preview_file = with(|s| {
        if !s.preview {
            return None;
        }
        s.file
            .clone()
            .filter(|f| s.local_file_id.as_deref() == Some(&f.drive_file_id))
    });
    let Some(file) = preview_file else {
        let _ = js::player_play(&file_id, &url, JsValue::NULL, JsValue::NULL, false).await;
        return;
    };

    let range = with(|s| {
        s.range
            .get_or_insert_with(|| preview_range(file.track.as_ref(), s.local_duration))
            .clone()
    });
    let mut position = local_position();
    let start = with(|s| {
        let mut start = None;
        if !s.preview_start_applied && position < range.start {
            start = Some(range.start);
            position = range.start;
        }
        s.preview_start_applied = true;
        start
    });
    // Already past the end means the user seeked there: let it play on.
    let stop = range.end.filter(|&end| position < end);
    changed();
    let _ = js::player_play(&file_id, &url, js::opt_f64(start), js::opt_f64(stop), true).await;
}

fn local_position() -> f64 {
    let p = js::player_position();
    js_sys::Reflect::get(&p, &JsValue::from_str("current"))
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or_else(|| with(|s| s.local_time))
}

/// Loads a row and plays it: in gig preview from its load cue with the end
/// bound armed, otherwise from the top.
async fn play_entry(file: Row) {
    // Until the token arrives this row is where Next/Previous steps from, and
    // a newer pick that arrives meanwhile wins outright.
    let generation = with(|s| {
        s.play_generation += 1;
        s.requested = Some(Rc::clone(&file));
        s.play_generation
    });
    // Expired between tracks: one silent try before asking the user.
    let token = match auth::current_token().await {
        Some(t) => Some(t),
        None => auth::refresh_token().await,
    };
    if with(|s| s.play_generation != generation) {
        return;
    }
    let file_id = file.drive_file_id.clone();
    let start = with(|s| {
        s.requested = None;
        let index = index_in(&s.queue, &file);
        if index >= 0 {
            s.last_index = index;
        }
        s.file = Some(Rc::clone(&file));
        s.title = Some(
            file.track
                .as_ref()
                .and_then(|t| t.title.clone())
                .unwrap_or_else(|| {
                    browser::file_name(file.track.as_ref().map_or("", |t| t.path.as_str()))
                        .to_owned()
                }),
        );
        s.current_url = Some(url_for(&file));
        s.is_wav = file.can_waveform() && drive_audio::is_uncompressed(&file);
        s.local_time = 0.0;
        // Traktor's PLAYTIME until the player reports its own.
        s.local_duration = file.playtime_float().unwrap_or(0.0);
        s.range = s
            .preview
            .then(|| preview_range(file.track.as_ref(), s.local_duration));
        s.preview_start_applied = s.preview;
        s.range.as_ref().map_or(0.0, |r| r.start)
    });

    ensure_module();

    let Some(_token) = token else {
        // Nothing to fetch it with. Stop the old track, show this one, and let
        // the sign-in prompt start it; preview mode and its range stay.
        let _ = js::player_stop();
        with(|s| {
            s.start_after_sign_in = Some(Rc::clone(&file));
            s.local_file_id = Some(file_id.clone());
            s.local_state = PlaybackState::Unauthorized;
        });
        changed();
        return;
    };

    with(|s| {
        s.start_after_sign_in = None;
        // The same file already loaded is restarted in place: no new load, so no
        // loadstart would ever clear a Loading state.
        if s.local_file_id.as_deref() != Some(&file_id) {
            s.local_state = PlaybackState::Loading;
        }
        s.local_file_id = Some(file_id.clone());
    });
    // Before play: a file already downloaded then plays from memory.
    plan_prefetch();
    if with(|s| s.play_generation != generation) {
        return;
    }
    changed();
    auth::sync_proxy_cookie().await;
    if with(|s| s.play_generation != generation) {
        return;
    }
    let (url, end) = with(|s| {
        (
            s.current_url.clone().unwrap_or_default(),
            s.range.as_ref().and_then(|r| r.end),
        )
    });
    let _ = js::player_play(
        &file_id,
        &url,
        JsValue::from_f64(start),
        js::opt_f64(end),
        true,
    )
    .await;
}

/// The player bar's "Sign in again to continue". Runs inside the click, which
/// lets Google's popup open; then picks up exactly where playback stopped.
pub async fn sign_in_to_continue() {
    if auth::refresh_token().await.is_none() {
        errors::info(
            "Still signed out — playback stays paused",
            Some(
                "Google sign-in was closed or blocked. Click \"Sign in again to continue\" to retry."
                    .to_owned(),
            ),
        );
        changed();
        return;
    }

    if let Some(next) = with(|s| s.start_after_sign_in.take()) {
        play_entry(next).await;
        return;
    }

    ensure_module();
    auth::sync_proxy_cookie().await;
    with(|s| s.local_state = PlaybackState::Loading);
    changed();
    let resumed = js::player_resume().unwrap_or(false);
    if !resumed
        && let Some((id, url)) = with(|s| s.local_file_id.clone().zip(s.current_url.clone()))
    {
        let _ = js::player_play(&id, &url, JsValue::NULL, JsValue::NULL, false).await;
    }
}

/// Loads a track paused at `position` without playing it: a reload brings back
/// the last session's track.
pub async fn cue(file_id: &str, title: Option<String>, is_wav: bool, duration: f64, position: f64) {
    if with(|s| s.local_file_id.is_some()) {
        return;
    }
    let url = drive_audio::url_for(file_id);
    with(|s| {
        // The row, if the page already queued it; otherwise offer_queue adopts
        // it when the playlist's rows arrive.
        s.file = s.queue.iter().find(|f| f.drive_file_id == file_id).cloned();
        if let Some(f) = &s.file {
            s.last_index = index_in(&s.queue, f);
        }
        s.title = title;
        s.current_url = Some(url.clone());
        s.is_wav = is_wav;
        s.local_file_id = Some(file_id.to_owned());
        s.local_time = position;
        s.local_duration = duration;
        s.local_state = PlaybackState::Paused;
        s.preview_start_applied = false;
        s.requested = None;
    });
    ensure_module();
    changed();
    auth::sync_proxy_cookie().await;
    let _ = js::player_cue(file_id, &url, position);
}

/// Play whatever is loaded.
pub async fn resume() {
    if needs_sign_in() {
        sign_in_to_continue().await;
        return;
    }
    if !module_ready() {
        return;
    }
    resume_local().await;
}

pub fn pause() {
    if module_ready() {
        let _ = js::player_pause();
    }
}

pub fn seek(seconds: f64) {
    if module_ready() {
        let _ = js::player_seek(seconds);
    }
}

/* ---------- player.js callbacks ---------- */

fn on_progress(current_time: f64, duration: f64) {
    with(|s| {
        s.local_time = current_time;
        // A sliced 206 response can leave duration Infinity until enough is
        // buffered; the track's own PLAYTIME is better then.
        if duration.is_finite() && duration > 0.0 {
            s.local_duration = duration;
        }
    });
    changed();
}

fn on_playback_state_changed(state: &str, file_id: Option<String>) {
    // player.js saw the preview's end bound go by. The next track's load is
    // what changes state.
    if state == "previewEnd" {
        if preview_active() {
            advance();
        }
        return;
    }

    let (preview, continuous, title) = with(|s| {
        s.local_state = match state {
            "loading" => {
                if s.local_state == PlaybackState::Playing {
                    PlaybackState::Playing
                } else {
                    PlaybackState::Loading
                }
            }
            // canplay also fires after a seek while paused, and for a cued track.
            "ready" => {
                if matches!(
                    s.local_state,
                    PlaybackState::Playing | PlaybackState::Paused
                ) {
                    s.local_state
                } else {
                    PlaybackState::Loading
                }
            }
            "playing" => PlaybackState::Playing,
            // A set that just finished is exactly the one you want to scrub back into.
            "paused" | "ended" => PlaybackState::Paused,
            "unauthorized" => PlaybackState::Unauthorized,
            "error" | "blocked" => PlaybackState::Error,
            _ => PlaybackState::Idle,
        };

        if state == "ended" {
            s.local_time = 0.0;
        } else if state == "idle" {
            s.local_file_id = None;
            s.local_time = 0.0;
            s.prefetching = false;
        } else if let Some(id) = &file_id {
            s.local_file_id = Some(id.clone());
        }

        if state == "playing" {
            s.consecutive_failures = 0;
        }
        if state == "unauthorized" {
            // player.js already tried one silent renewal and holds the position.
            s.start_after_sign_in = None;
        }
        (s.preview, s.continuous, s.title.clone().unwrap_or_default())
    });

    let id = file_id.unwrap_or_default();
    match state {
        "error" if preview => {
            let failures = with(|s| {
                s.consecutive_failures += 1;
                s.consecutive_failures
            });
            if failures >= MAX_CONSECUTIVE_FAILURES {
                end_preview_because(&format!(
                    "{MAX_CONSECUTIVE_FAILURES} tracks in a row failed"
                ));
                errors::report(
                    "Gig preview stopped",
                    Some(format!(
                        "{MAX_CONSECUTIVE_FAILURES} tracks in a row failed to play. Last: {title} (fileId {id})."
                    )),
                );
            } else {
                errors::info(
                    &format!("Skipped \"{title}\" — it would not play"),
                    Some(format!("fileId {id}.")),
                );
                advance();
            }
        }
        "error" => errors::report(
            "Playback failed",
            Some(format!(
                "fileId {id}. The browser could not decode or fetch the audio."
            )),
        ),
        "blocked" => errors::report(
            "Playback blocked by the browser",
            Some(
                "Autoplay was refused. Click play again — browsers require a direct user gesture."
                    .to_owned(),
            ),
        ),
        "ended" if preview || continuous => advance(),
        _ => {}
    }

    changed();
}
