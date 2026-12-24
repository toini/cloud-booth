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
//! While a Cast session is connected it routes to the TV instead, so neither a
//! play button nor the player bar has to know which output it is driving. And
//! when another of this account's devices is playing and this tab has nothing of
//! its own loaded, it routes to that device ([`is_remote`], ADR 20261018-63).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use tgd_core::models::cue_markers::preview_range;
use tgd_core::models::{FileEntry, PreviewRange};
use tgd_core::remote::{PlayerSnapshot, command_kind};

use crate::browser;
use crate::notify;
use crate::services::audio::{self, Event, Mixer, PlanItem};
use crate::services::drive_audio;
use crate::services::{auth, cast, errors, remote, remote_bridge};

const CONTINUOUS_PLAY_KEY: &str = "player:continuous-play";

/// Gig preview gives up after this many tracks fail in a row.
const MAX_CONSECUTIVE_FAILURES: u32 = 3;

/// How long "Preview stopped: …" stays in the player bar.
const STOPPED_REASON_SHOWN_FOR: Duration = Duration::from_secs(8);

/// Starts the queue id of search results, which are no playlist (services/search.rs).
pub const SEARCH_QUEUE_PREFIX: &str = "search:";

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
    /// The remembered track's file and artist, shown until its row is here.
    cued_artist: Option<(String, String)>,
    file: Option<Row>,
    is_wav: bool,
    continuous: bool,
    mixer: Mixer,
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
    autoplay_blocked: bool,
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
            cued_artist: None,
            file: None,
            is_wav: false,
            continuous: false,
            mixer: Mixer::default(),
            preview: false,
            range: None,
            current_url: None,
            start_after_sign_in: None,
            buffer: BufferStatus::default(),
            prefetching: false,
            preview_stopped_reason: None,
            stopped_reason_generation: 0,
            autoplay_blocked: false,
        }
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Every access is a short borrow that ends before any JS call, because JS
/// calls back into this module.
fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    crate::platform::check_ui_thread("player");
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn changed() {
    notify::player_changed();
    crate::services::memory::on_player_changed();
    remote_bridge::on_player_changed();
    #[cfg(target_arch = "wasm32")]
    crate::services::media_session::on_player_changed();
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

/// Another of this account's devices is playing and this tab has nothing of its
/// own loaded, so the bar shows and controls that device (ADR 20261018-63).
#[must_use]
pub fn is_remote() -> bool {
    remote::remote_snapshot().is_some()
        && with(|s| s.local_file_id.is_none())
        && !cast::is_connected()
}

fn remote_player() -> Option<PlayerSnapshot> {
    if is_remote() {
        remote::remote_snapshot()
    } else {
        None
    }
}

/// "Mac · Chrome", the device the bar is controlling.
#[must_use]
pub fn remote_device_name() -> Option<String> {
    remote_player().map(|r| r.device_name)
}

/// The remote player is casting; the TV's name.
#[must_use]
pub fn remote_cast_device_name() -> Option<String> {
    remote_player().and_then(|r| r.cast_device_name)
}

/// The remote player refused to start without a click (autoplay policy).
#[must_use]
pub fn remote_blocked() -> bool {
    remote_player().is_some_and(|r| r.state == "Blocked")
}

/// The remote player's Google session expired.
#[must_use]
pub fn remote_needs_sign_in() -> bool {
    remote_player().is_some_and(|r| r.needs_sign_in)
}

/// The browser refused play() without a user gesture; cleared by the next play.
#[must_use]
pub fn autoplay_blocked() -> bool {
    with(|s| s.autoplay_blocked)
}

fn parse_state(name: &str) -> PlaybackState {
    match name {
        "Loading" => PlaybackState::Loading,
        "Playing" => PlaybackState::Playing,
        "Paused" | "Blocked" => PlaybackState::Paused,
        "Error" => PlaybackState::Error,
        "Unauthorized" => PlaybackState::Unauthorized,
        _ => PlaybackState::Idle,
    }
}

#[must_use]
pub fn current_file_id() -> Option<String> {
    if let Some(r) = remote_player() {
        return r.track.map(|t| t.file_id);
    }
    if cast::is_connected() {
        return cast::current_file_id();
    }
    with(|s| s.local_file_id.clone())
}

#[must_use]
pub fn state() -> PlaybackState {
    if let Some(r) = remote_player() {
        return parse_state(&r.state);
    }
    if cast::is_connected() {
        return cast::state();
    }
    with(|s| s.local_state)
}

#[must_use]
pub fn current_time() -> f64 {
    if remote_player().is_some() {
        return remote::remote_position();
    }
    if cast::is_connected() {
        return cast::current_time();
    }
    with(|s| s.local_time)
}

#[must_use]
pub fn duration() -> f64 {
    if let Some(r) = remote_player() {
        return r.track.map_or(0.0, |t| t.duration);
    }
    if cast::is_connected() {
        return cast::duration();
    }
    with(|s| s.local_duration)
}

/// Which output is driving, so the player bar can label itself.
#[must_use]
pub fn is_casting() -> bool {
    remote_player().is_none() && cast::is_connected()
}

#[must_use]
pub fn cast_device_name() -> Option<String> {
    cast::device_name()
}

/// Describes the loaded media, not the output.
#[must_use]
pub fn current_title() -> Option<String> {
    if let Some(r) = remote_player() {
        return r.track.and_then(|t| t.title);
    }
    with(|s| s.title.clone())
}

/// The loaded track's artist: its row's, or the remembered one until the row is here.
#[must_use]
pub fn current_artist() -> Option<String> {
    with(|s| match &s.file {
        Some(f) => f.track.as_ref().and_then(|t| t.artist.clone()),
        None => s
            .cued_artist
            .as_ref()
            .filter(|(id, _)| s.local_file_id.as_deref() == Some(id.as_str()))
            .map(|(_, artist)| artist.clone()),
    })
}

/// The proxy URL for the loaded file. No token in it: auth.js keeps the
/// current one in a cookie.
#[must_use]
pub fn current_url() -> Option<String> {
    with(|s| s.current_url.clone())
}

/// Playback stopped because the token ran out and could not be renewed
/// without the user; the player bar offers a one-click sign-in. Local only: a
/// remote player's is [`remote_needs_sign_in`].
#[must_use]
pub fn needs_sign_in() -> bool {
    !is_remote() && !cast::is_connected() && with(|s| s.local_state == PlaybackState::Unauthorized)
}

/// The playlist row that is loaded, for its cues and format. `None` for a remote player.
#[must_use]
pub fn current_file() -> Option<Row> {
    if remote_player().is_some() {
        return None;
    }
    with(|s| s.file.clone())
}

#[must_use]
pub fn current_is_wav() -> bool {
    if let Some(r) = remote_player() {
        return r.track.is_some_and(|t| t.is_wav);
    }
    with(|s| s.is_wav)
}

#[must_use]
pub fn continuous_play() -> bool {
    if let Some(r) = remote_player() {
        return r.continuous;
    }
    with(|s| s.continuous)
}

#[must_use]
pub fn preview_active() -> bool {
    if let Some(r) = remote_player() {
        return r.preview_active;
    }
    with(|s| s.preview)
}

/// How the local track is held, or `None` with nothing loaded here (a remote
/// player and the TV fetch for themselves).
#[must_use]
pub fn buffer() -> Option<BufferStatus> {
    if remote_player().is_some() || cast::is_connected() {
        return None;
    }
    with(|s| {
        (s.local_file_id.is_some() && s.file.as_ref().is_none_or(|f| f.external.is_none()))
            .then(|| s.buffer.clone())
    })
}

/// The range the current track plays in gig preview; `None` outside it.
#[must_use]
pub fn current_range() -> Option<PreviewRange> {
    if let Some(r) = remote_player() {
        return r.preview.map(|p| PreviewRange {
            start: p.start,
            end: p.end,
            note: p.note,
        });
    }
    with(|s| s.range.clone())
}

/// 1-based position of the current track in the queue, 0 when not in it.
#[must_use]
pub fn queue_position() -> isize {
    if let Some(r) = remote_player() {
        return isize::try_from(r.queue_position).unwrap_or(0);
    }
    with(|s| s.file.as_ref().map_or(0, |f| index_in(&s.queue, f) + 1))
}

#[must_use]
pub fn queue_count() -> usize {
    if let Some(r) = remote_player() {
        return usize::try_from(r.queue_count).unwrap_or(0);
    }
    with(|s| s.queue.len())
}

#[must_use]
pub fn has_queue() -> bool {
    queue_count() > 0
}

/// The playlist whose rows the queue holds, if any.
#[must_use]
pub fn queue_playlist_uuid() -> Option<String> {
    with(|s| s.queue_playlist.clone()).filter(|q| !q.starts_with(SEARCH_QUEUE_PREFIX))
}

#[must_use]
pub fn preview_stopped_reason() -> Option<String> {
    with(|s| s.preview_stopped_reason.clone())
}

/// The file loaded on this tab's own output: the TV while casting, else the element.
fn loaded_here() -> Option<String> {
    if cast::is_connected() {
        cast::current_file_id()
    } else {
        with(|s| s.local_file_id.clone())
    }
}

/// Whether `row` is the loaded track's row. Of the queue's rows only the one
/// that was played counts; a row outside the queue counts by its file, as does
/// any row when the player does not know which row it is on (a remote player,
/// or a Cast session whose media another sender changed).
#[must_use]
pub fn is_current_row(row: &Row) -> bool {
    let current = current_file_id();
    if row.drive_file_id.is_empty() || current.as_deref() != Some(&row.drive_file_id) {
        return false;
    }
    if remote_player().is_some() {
        return true;
    }
    with(|s| match &s.file {
        Some(f) if f.drive_file_id == row.drive_file_id => {
            Rc::ptr_eq(f, row) || !contains(&s.queue, row)
        }
        _ => true,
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
    let current_file = current_file();
    let current_id = current_file_id();
    with(|s| {
        let rows = if s.offer_playlist.is_some() {
            &s.offer
        } else {
            &s.queue
        };
        current_file
            .as_ref()
            .filter(|f| current_id.as_deref() == Some(&f.drive_file_id))
            .and_then(|f| at(rows, index_in(rows, f)))
            .or_else(|| rows.first().cloned())
    })
}

/* ---------- player.js ---------- */

fn ensure_module() {
    if with(|s| s.module_ready) {
        return;
    }
    audio::init(|event| match event {
        Event::Progress(time, duration) => on_progress(time, duration),
        Event::State(state, file_id) => on_playback_state_changed(&state, file_id),
        Event::Buffer(state, fraction, next_ready, network) => {
            on_buffer_changed(state, fraction, next_ready, network);
        }
    });
    with(|s| s.module_ready = true);
}

fn module_ready() -> bool {
    with(|s| s.module_ready)
}

/// The underlying media element, so the waveform attaches to it rather than
/// loading a second copy of a 1-2 GB file.
#[cfg(target_arch = "wasm32")]
#[must_use]
pub fn media_element() -> wasm_bindgen::JsValue {
    ensure_module();
    audio::element()
}

/* ---------- queue and modes ---------- */

/// A playlist page's rows in table order, offered on load and every re-sort.
/// Adopted as the queue when they are its own playlist (a re-sort), when
/// nothing is loaded that they would displace, or when one is played.
pub fn offer_queue(playlist_uuid: &str, rows_in_table_order: &[Row]) {
    let loaded = loaded_here();
    let adopt = with(|s| {
        s.offer = rows_in_table_order
            .iter()
            .filter(|f| !f.drive_file_id.is_empty())
            .cloned()
            .collect();
        s.offer_playlist = Some(playlist_uuid.to_owned());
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
    let loaded = loaded_here();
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
            // Pausing the queue's own row is no new pick: search results share a track's row from one query to
            // the next, and the queue stays the results it was played from.
            && !(contains(&s.queue, file) && s.file.as_ref().is_some_and(|f| Rc::ptr_eq(f, file)))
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

/// What the DJ engine needs of a track to mix into or out of it (ADR 20261220-83 §3): its tempo and the start of
/// its beatgrid cue (`CUE_V2 TYPE="4"`), in ms.
pub(crate) fn grid_of(track: Option<&tgd_core::nml::Track>) -> (Option<f64>, Option<f64>) {
    let Some(t) = track else {
        return (None, None);
    };
    let grid_ms = t
        .cue_points
        .iter()
        .find(|c| c.kind == tgd_core::nml::CuePointType::AutoGrid)
        .map(|c| c.start);
    (t.bpm.map(f64::from), grid_ms)
}

/// A file as `audio::plan` takes it, with nothing said yet about when or how it plays.
fn plan_item(file: Option<&FileEntry>, id: &str) -> PlanItem {
    let track = file.and_then(|f| f.track.as_ref());
    let (bpm, grid_ms) = grid_of(track);
    PlanItem {
        id: id.to_owned(),
        bytes: file.and_then(drive_audio::estimated_bytes),
        stream: file.is_some_and(|f| !f.can_cache()),
        title: track.and_then(|t| t.title.clone()).unwrap_or_else(|| {
            browser::file_name(track.map_or("", |t| t.path.as_str())).to_owned()
        }),
        artist: track.and_then(|t| t.artist.clone()).unwrap_or_default(),
        bpm,
        grid_ms,
        ..PlanItem::default()
    }
}

/// Tells player.js which files to download whole: the loaded track, then the
/// one Next (or continuous play, or gig preview) would start.
fn plan_prefetch() {
    if cast::is_connected() {
        return;
    }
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
        let current = plan_item(loaded.as_deref(), &local);
        let next = next_entry(s).map(|n| {
            let range = s
                .preview
                .then(|| preview_range(n.track.as_ref(), n.playtime_float().unwrap_or(0.0)));
            PlanItem {
                url: Some(url_for(&n)),
                start: Some(range.as_ref().map_or(0.0, |r| r.start)),
                end: range.as_ref().and_then(|r| r.end),
                auto: s.preview || s.continuous,
                mix: s.preview,
                ..plan_item(Some(&n), &n.drive_file_id)
            }
        });
        Some((current, next))
    });
    if let Some((current, next)) = plan {
        audio::plan(&current, next.as_ref());
    }
}

/// The queue row after the loaded one, or `None` at the end.
/// A track that would not play: skipped in gig preview, else reported.
fn failed(id: &str, title: &str, preview: bool) {
    if !preview {
        errors::report(
            "Playback failed",
            Some(match audio::failure() {
                Some(reason) => format!("fileId {id}. {reason}"),
                None => format!("fileId {id}. The browser could not decode or fetch the audio."),
            }),
        );
        return;
    }
    let reason = audio::failure().map_or_else(String::new, |r| format!(" {r}"));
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
                "{MAX_CONSECUTIVE_FAILURES} tracks in a row failed to play. Last: {title} (fileId {id}).{reason}"
            )),
        );
    } else {
        errors::info(
            &format!("Skipped \"{title}\" — it would not play"),
            Some(format!("fileId {id}.{reason}")),
        );
        advance();
    }
}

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
    replan_queue();
    changed();
    browser::local_set(CONTINUOUS_PLAY_KEY, if on { "1" } else { "0" });
}

/// The tempo and EQ controls. Not remembered: a reload starts flat.
#[must_use]
pub fn mixer() -> Mixer {
    with(|s| s.mixer)
}

/// The tempo this device's DJ engine plays at, or `None` when it is not what plays: no tempo or EQ then.
#[must_use]
pub fn mixer_tempo() -> Option<f64> {
    if is_remote() || is_casting() || !module_ready() {
        return None;
    }
    audio::mixer_tempo()
}

pub fn change_mixer(change: impl FnOnce(&mut Mixer)) {
    let now = with(|s| {
        change(&mut s.mixer);
        s.mixer
    });
    audio::set_mixer(&now);
    changed();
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
    crate::platform::spawn(async move {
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
        audio::set_bounds(None);
    }
    replan_queue();
    changed();
}

/// Whether the player moves on by itself changed: the output may have the next track queued already.
fn replan_queue() {
    if with(|s| s.prefetching) {
        plan_prefetch();
    }
}

/* ---------- stepping ---------- */

pub async fn next() {
    if is_remote() {
        send_remote(command_kind::NEXT, None).await;
    } else {
        step(1).await;
    }
}

pub async fn previous() {
    if is_remote() {
        send_remote(command_kind::PREVIOUS, None).await;
    } else {
        step(-1).await;
    }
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
    crate::platform::spawn(async {
        next().await;
        with(|s| s.advancing = false);
    });
}

/* ---------- playback ---------- */

/// A row's play button.
pub async fn toggle(file: Row) {
    // The row the other device is playing: control it there. Any other row
    // plays here, and this tab takes over as the player (last press wins).
    if is_remote() && current_file_id().as_deref() == Some(file.drive_file_id.as_str()) {
        let kind = if state() == PlaybackState::Playing {
            command_kind::PAUSE
        } else {
            command_kind::PLAY
        };
        send_remote(kind, None).await;
        return;
    }

    adopt_offer_for(&file);

    // Another row of the same file (a playlist that lists it twice) is a
    // different pick, not a pause: it restarts from that row.
    let other_row = with(|s| {
        s.file
            .as_ref()
            .is_some_and(|f| f.drive_file_id == file.drive_file_id && !Rc::ptr_eq(f, &file))
            && contains(&s.queue, &file)
    });
    if loaded_here().as_deref() != Some(&file.drive_file_id) || other_row {
        play_entry(file).await;
        return;
    }

    if cast::is_connected() {
        // The token the page held can be over an hour old; read the current one.
        let token = auth::current_token().await.unwrap_or_default();
        cast::toggle(&file, &token).await;
        return;
    }

    if needs_sign_in() {
        sign_in_to_continue().await;
        return;
    }

    ensure_module();
    if matches!(
        with(|s| s.local_state),
        PlaybackState::Playing | PlaybackState::Loading
    ) {
        audio::pause();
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
        audio::play(&file_id, &url, None, None, false).await;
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
    audio::play(&file_id, &url, start, stop, true).await;
}

fn local_position() -> f64 {
    audio::position().unwrap_or_else(|| with(|s| s.local_time))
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
    with(|s| s.requested = None);
    let casting = cast::is_connected();
    if token.is_none() && casting {
        errors::report(
            "Cannot play the next track — the Google session expired",
            Some("Sign in again and press play.".to_owned()),
        );
        if with(|s| s.preview) {
            end_preview_because("the Google session expired");
        }
        return;
    }
    if casting && !file.can_cast() {
        // The TV fetches by itself and has no cookie of ours; a store stream
        // stays on this device (ADR 20261025-54 §2.5).
        errors::info(
            "Discover previews play on this device only",
            Some("Disconnect the TV to listen here.".to_owned()),
        );
        if with(|s| s.preview) {
            end_preview_because("a Discover preview cannot be cast");
        }
        return;
    }
    let file_id = file.drive_file_id.clone();
    let start = with(|s| {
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

    if casting && let Some(token) = &token {
        // Always a fresh LOAD, even for the file already on the TV.
        cast::load(&file, token, start).await;
        return;
    }

    ensure_module();

    let Some(_token) = token else {
        // Nothing to fetch it with. Stop the old track, show this one, and let
        // the sign-in prompt start it; preview mode and its range stay.
        audio::stop();
        // On Android the sign-in is a page of its own, and something else in the app may have found the session
        // ended before the media service did.
        if auth::left_signed_out().await {
            with(|s| {
                // Play starts it after the sign-in.
                s.local_file_id = Some(file_id.clone());
                s.local_state = PlaybackState::Idle;
            });
            if with(|s| s.preview) {
                end_preview_because("the Google session expired");
            }
            changed();
            return;
        }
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
    audio::play(&file_id, &url, Some(start), end, true).await;
}

/// The player bar's "Sign in again to continue". Runs inside the click, which
/// lets Google's popup open; then picks up exactly where playback stopped.
pub async fn sign_in_to_continue() {
    if auth::refresh_token().await.is_none() {
        if auth::left_signed_out().await {
            return;
        }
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
    let resumed = audio::resume();
    if !resumed
        && let Some((id, url)) = with(|s| s.local_file_id.clone().zip(s.current_url.clone()))
    {
        audio::play(&id, &url, None, None, false).await;
    }
}

/// Loads a track paused at `position` without playing it: a reload brings back
/// the last session's track.
pub async fn cue(
    file_id: &str,
    title: Option<String>,
    artist: Option<String>,
    is_wav: bool,
    duration: f64,
    position: f64,
) {
    if with(|s| s.local_file_id.is_some()) {
        return;
    }
    let playing = audio::adopt().await;
    if with(|s| s.local_file_id.is_some()) {
        return; // the user pressed play meanwhile
    }
    let adopted = playing.is_some();
    let cued_artist = artist.map(|a| (file_id.to_owned(), a));
    let (file_id, title, is_wav, duration, position) = match playing {
        // Its row, and whether it is a WAV, come with the playlist's rows.
        Some(p) if p.id != file_id => (p.id, Some(p.title), false, p.duration, p.position),
        // The saved title can be the track before it.
        Some(p) => {
            let title = Some(p.title).filter(|t| !t.is_empty()).or(title);
            (p.id, title, is_wav, p.duration, p.position)
        }
        None => (file_id.to_owned(), title, is_wav, duration, position),
    };
    let file_id = file_id.as_str();
    let url = drive_audio::url_for(file_id);
    with(|s| {
        // The row, if the page already queued it; otherwise offer_queue adopts
        // it when the playlist's rows arrive.
        s.file = s.queue.iter().find(|f| f.drive_file_id == file_id).cloned();
        if let Some(f) = &s.file {
            s.last_index = index_in(&s.queue, f);
        }
        s.title = title;
        s.cued_artist = cued_artist;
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
    if !adopted {
        audio::cue(file_id, &url, position);
    }
    // Next outside the app works from here on, once the track's playlist is here. Not on the web, where planning
    // downloads files: a restored track may never be played.
    if cfg!(not(target_arch = "wasm32")) {
        plan_prefetch();
    }
}

/// Play whatever is loaded.
pub async fn resume() {
    if is_remote() {
        send_remote(command_kind::PLAY, None).await;
        return;
    }
    if cast::is_connected() {
        cast::play_or_pause();
        return;
    }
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
    if is_remote() {
        crate::platform::spawn(send_remote(command_kind::PAUSE, None));
        return;
    }
    if cast::is_connected() {
        cast::play_or_pause();
        return;
    }
    if module_ready() {
        audio::pause();
    }
}

pub fn seek(seconds: f64) {
    if is_remote() {
        crate::platform::spawn(send_remote(command_kind::SEEK, Some(seconds)));
        return;
    }
    if cast::is_connected() {
        cast::seek(seconds);
        return;
    }
    if module_ready() {
        audio::seek(seconds);
    }
}

async fn send_remote(kind: &'static str, seconds: Option<f64>) {
    let assumed = match kind {
        command_kind::PLAY => Some("Playing"),
        command_kind::PAUSE => Some("Paused"),
        _ => None,
    };
    let before = assumed.and_then(remote::assume_state);
    if before.is_some() {
        changed();
    }
    let result = remote::send(kind, seconds).await;
    if !result.ok {
        // It did not: show what it was doing, unless it has said something else since.
        if let Some(before) = before
            && remote::remote_snapshot().map(|s| s.state).as_deref() == assumed
        {
            remote::assume_state(&before);
            changed();
        }
        let name = remote_device_name().unwrap_or_else(|| "The other device".to_owned());
        errors::info(&format!("{name} did not take that"), result.reason);
    }
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
/// Stops the local element only. A Cast session deliberately survives
/// navigation: browsing to another playlist must not silence the TV.
pub fn stop() {
    if module_ready() {
        audio::stop();
    }
}

/* ---------- Cast and remote events ---------- */

/// The remote room changed.
pub fn on_remote_changed() {
    changed();
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
/// The TV's transitions reach subscribers the same way the element's do.
/// Connecting also silences this browser, or the set plays in two places.
pub fn on_cast_changed() {
    if cast::is_connected()
        && matches!(
            with(|s| s.local_state),
            PlaybackState::Playing | PlaybackState::Loading
        )
    {
        stop();
    }
    changed();
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
/// The receiver has no "stop at" for a single LOAD, so the preview end on the
/// TV is checked here, on its ~1 s position ticks.
pub fn on_cast_progress() {
    let end = with(|s| s.range.as_ref().and_then(|r| r.end).filter(|_| s.preview));
    if let Some(end) = end
        && cast::is_connected()
        && cast::state() == PlaybackState::Playing
        && cast::current_time() >= end
    {
        advance();
    }
    changed();
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
/// The TV played a track to its end.
pub fn on_cast_finished() {
    if with(|s| s.preview || s.continuous) {
        advance();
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
            "skipped" | "skippedBack" | "moved" => PlaybackState::Loading,
            "unauthorized" => PlaybackState::Unauthorized,
            "error" | "blocked" => PlaybackState::Error,
            _ => PlaybackState::Idle,
        };

        if matches!(state, "ended" | "skipped" | "skippedBack" | "moved") {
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
        if state == "playing" || state == "idle" {
            s.autoplay_blocked = false;
        }
        if state == "blocked" {
            s.autoplay_blocked = true;
        }
        if state == "unauthorized" {
            // player.js already tried one silent renewal and holds the position.
            s.start_after_sign_in = None;
        }
        (s.preview, s.continuous, s.title.clone().unwrap_or_default())
    });

    let id = file_id.unwrap_or_default();
    if state == "error" && cfg!(not(target_arch = "wasm32")) {
        // The media service renews the token by itself, and only fails when the account's access was withdrawn.
        crate::platform::spawn(async move {
            if auth::left_signed_out().await {
                if preview {
                    end_preview_because("the Google session expired");
                }
                audio::stop();
            } else {
                failed(&id, &title, preview);
            }
            changed();
        });
        changed();
        return;
    }
    match state {
        "error" => failed(&id, &title, preview),
        "blocked" => errors::report(
            "Playback blocked by the browser",
            Some(
                "Autoplay was refused. Click play again — browsers require a direct user gesture."
                    .to_owned(),
            ),
        ),
        "ended" if preview || continuous => advance(),
        "skipped" => advance(),
        "moved" => {
            with(|s| {
                s.file = s.queue.iter().find(|f| f.drive_file_id == id).cloned();
                if let Some(f) = &s.file {
                    s.last_index = index_in(&s.queue, f);
                }
                s.title = Some(audio::title());
                s.current_url = Some(drive_audio::url_for(&id));
                s.is_wav = false;
                s.range = None;
            });
            plan_prefetch();
        }
        "skippedBack" => crate::platform::spawn(previous()),
        _ => {}
    }

    changed();
}
