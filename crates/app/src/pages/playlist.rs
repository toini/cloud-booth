//! `Pages/Playlist.razor`: one Traktor playlist as a sortable table.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Duration;

use dioxus::prelude::*;
use tgd_core::models::playlist_entry::separator_label;
use tgd_core::models::{EntryKind, FileEntry, PlaylistEntry, track_date, track_time};
use tgd_core::nml::{Collection, Playlist as NmlPlaylist};

use crate::browser::{self, Stopwatch, perf};
use crate::components::audio_track::AudioTrack;
use crate::components::column_picker::{Choice, ColumnPicker};
use crate::components::set_detail::SetDetail;
#[cfg(target_arch = "wasm32")]
use crate::js;
use crate::notify;
use crate::services::drive::{self, DriveError};
use crate::services::player::{self, Row, RowRef};
use crate::services::{auth, collection, errors};

/// Comment2 is Traktor's "Comment 2", which the NML stores as INFO RATING (the
/// star rating is RANKING), hence `track.rating` below. The names are stored in
/// `playlist-sort:{uuid}` as the .NET enum wrote them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortColumn {
    Index,
    Title,
    Artist,
    Release,
    Folder,
    Label,
    Comment2,
    Comment,
    Rating,
    Bpm,
    Length,
    Added,
}

impl SortColumn {
    const ALL: [Self; 12] = [
        Self::Index,
        Self::Title,
        Self::Artist,
        Self::Release,
        Self::Folder,
        Self::Label,
        Self::Comment2,
        Self::Comment,
        Self::Rating,
        Self::Bpm,
        Self::Length,
        Self::Added,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Index => "Index",
            Self::Title => "Title",
            Self::Artist => "Artist",
            Self::Release => "Release",
            Self::Folder => "Folder",
            Self::Label => "Label",
            Self::Comment2 => "Comment2",
            Self::Comment => "Comment",
            Self::Rating => "Rating",
            Self::Bpm => "Bpm",
            Self::Length => "Length",
            Self::Added => "Added",
        }
    }

    /// `Enum.TryParse`: case-sensitive names, or the enum's number.
    fn parse(s: &str) -> Option<Self> {
        if let Ok(n) = s.trim().parse::<usize>() {
            return Self::ALL.get(n).copied();
        }
        Self::ALL.into_iter().find(|c| c.name() == s.trim())
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Sort {
    column: Option<SortColumn>,
    ascending: bool,
}

const DEFAULT_SORT: Sort = Sort {
    column: Some(SortColumn::Index),
    ascending: true,
};

const COLOR_NAMES: [&str; 8] = [
    "", "Red", "Orange", "Yellow", "Green", "Blue", "Violet", "Magenta",
];

#[derive(Clone, Copy)]
enum Render {
    Text,
    Title,
    Rating,
}

/// Expand, play and # are always shown and are not in this list. Title is
/// locked: a table of tracks with no names is not worth offering.
struct DataColumn {
    id: &'static str,
    label: &'static str,
    sort: SortColumn,
    header_class: &'static str,
    cell_class: &'static str,
    locked: bool,
    default_visible: bool,
    value: fn(&FileEntry) -> String,
    render: Render,
}

const FIXED_COLUMN_COUNT: usize = 2; // play, # (and expand, when shown)

fn track_str(f: &FileEntry, pick: fn(&tgd_core::nml::Track) -> Option<&String>) -> String {
    f.track.as_ref().and_then(pick).cloned().unwrap_or_default()
}

static DATA_COLUMNS: [DataColumn; 11] = [
    DataColumn {
        id: "title",
        label: "Title",
        sort: SortColumn::Title,
        header_class: "sortable",
        cell_class: "cell-title",
        locked: true,
        default_visible: true,
        value: title_of,
        render: Render::Title,
    },
    DataColumn {
        id: "artist",
        label: "Artist",
        sort: SortColumn::Artist,
        header_class: "sortable",
        cell_class: "cell-artist",
        locked: false,
        default_visible: true,
        value: |f| track_str(f, |t| t.artist.as_ref()),
        render: Render::Text,
    },
    // Off by default: the release is something to look up, not to read down a playlist.
    DataColumn {
        id: "release",
        label: "Release",
        sort: SortColumn::Release,
        header_class: "sortable",
        cell_class: "cell-release",
        locked: false,
        default_visible: false,
        value: |f| f.release.clone().unwrap_or_default(),
        render: Render::Text,
    },
    // Off by default: the playlist already says where its tracks belong.
    DataColumn {
        id: "folder",
        label: "Folder",
        sort: SortColumn::Folder,
        header_class: "sortable",
        cell_class: "cell-folder",
        locked: false,
        default_visible: false,
        value: |f| folder_of(f),
        render: Render::Text,
    },
    DataColumn {
        id: "label",
        label: "Label",
        sort: SortColumn::Label,
        header_class: "sortable",
        cell_class: "cell-label",
        locked: false,
        default_visible: true,
        value: |f| track_str(f, |t| t.label.as_ref()),
        render: Render::Text,
    },
    DataColumn {
        id: "comment2",
        label: "Comment 2",
        sort: SortColumn::Comment2,
        header_class: "sortable",
        cell_class: "cell-comment2",
        locked: false,
        default_visible: true,
        value: |f| track_str(f, |t| t.rating.as_ref()),
        render: Render::Text,
    },
    DataColumn {
        id: "comment",
        label: "Comment",
        sort: SortColumn::Comment,
        header_class: "sortable",
        cell_class: "cell-comment",
        locked: false,
        default_visible: true,
        value: |f| track_str(f, |t| t.comment.as_ref()),
        render: Render::Text,
    },
    DataColumn {
        id: "rating",
        label: "Rating",
        sort: SortColumn::Rating,
        header_class: "col-rating sortable",
        cell_class: "col-rating",
        locked: false,
        default_visible: true,
        value: |f| match stars_of(f.ranking) {
            0 => String::new(),
            n => format!("{n} of 5"),
        },
        render: Render::Rating,
    },
    // TEMPO BPM.
    DataColumn {
        id: "bpm",
        label: "BPM",
        sort: SortColumn::Bpm,
        header_class: "col-bpm sortable",
        cell_class: "col-bpm",
        locked: false,
        default_visible: true,
        value: |f| format_bpm(bpm_of(f)),
        render: Render::Text,
    },
    DataColumn {
        id: "length",
        label: "Length",
        sort: SortColumn::Length,
        header_class: "col-time sortable",
        cell_class: "col-time",
        locked: false,
        default_visible: true,
        value: |f| track_time::format(f.track.as_ref().and_then(|t| t.playtime_float)),
        render: Render::Text,
    },
    DataColumn {
        id: "added",
        label: "Added",
        sort: SortColumn::Added,
        header_class: "col-added sortable",
        cell_class: "col-added",
        locked: false,
        default_visible: true,
        value: |f| track_date::format(f.track.as_ref().and_then(|t| t.import_date.as_deref())),
        render: Render::Text,
    },
];

fn kind_attribute(f: &FileEntry) -> &'static str {
    match f.kind {
        EntryKind::Streaming => "streaming",
        EntryKind::NotInCollection => "not-in-collection",
        EntryKind::Separator => "separator",
        EntryKind::Track => {
            if f.is_playable() {
                "track"
            } else {
                "no-drive-file"
            }
        }
    }
}

fn not_playable_reason(f: &FileEntry) -> &'static str {
    match f.kind {
        EntryKind::Streaming => "Streaming track: there is no file to play",
        EntryKind::NotInCollection => "Not in the collection.nml in Drive",
        _ => "No matching file in Drive",
    }
}

fn marker_text(f: &FileEntry) -> Option<&'static str> {
    match f.kind {
        EntryKind::Streaming => Some("streaming"),
        EntryKind::NotInCollection => Some("not in collection"),
        _ => None,
    }
}

fn path_of(f: &FileEntry) -> &str {
    f.track.as_ref().map_or("", |t| t.path.as_str())
}

fn title_of(f: &FileEntry) -> String {
    f.track
        .as_ref()
        .and_then(|t| t.title.clone())
        .filter(|t| !t.is_empty())
        .or_else(|| Some(f.entry_title.clone()).filter(|t| !t.is_empty()))
        .unwrap_or_else(|| browser::file_name(path_of(f)).to_owned())
}

fn folder_of(f: &FileEntry) -> String {
    browser::folder_name(path_of(f)).to_owned()
}

/// Only recordings map to a playlist; an ordinary track does not.
fn is_recording(f: &FileEntry) -> bool {
    let path = path_of(f).to_lowercase();
    path.contains("/setit/") || path.contains("/gig preparation/") || path.contains("/recordings/")
}

/// The table's inline style: the narrowest it gets before it scrolls sideways,
/// and the title's share of its width. The title gets about 2.5 times what
/// each other text column does; those split what is left (playlist.css).
fn table_style(columns: &[&'static str], show_expand: bool) -> String {
    let fixed = 108 + if show_expand { 30 } else { 0 }; // play, #, expand
    let (mut width, mut others) = (fixed, 0_u32);
    for id in columns {
        width += match *id {
            "title" => 180,
            "rating" | "added" => 96,
            "bpm" => 72,
            "length" => 84,
            _ => {
                others += 1;
                90
            }
        };
    }
    // 55% is roughly what the fixed columns leave to the text columns.
    let share = if others == 0 {
        "auto".to_owned()
    } else {
        format!("{}%", 55 * 5 / (5 + 2 * others))
    };
    format!("min-width: {width}px; --title-width: {share}")
}

/// Whether the row gets an expander. Separator rows never do.
fn is_expandable(f: &FileEntry) -> bool {
    f.kind != EntryKind::Separator && is_recording(f)
}

/// The track's BPM; `None` when Traktor has none (no TEMPO, or 0).
fn bpm_of(f: &FileEntry) -> Option<f32> {
    f.track.as_ref().and_then(|t| t.bpm).filter(|&b| b > 0.0)
}

/// One decimal place, without a trailing ".0": 128.000061 is "128" and 127.53
/// is "127.5". Blank when there is no BPM.
pub(crate) fn format_bpm(bpm: Option<f32>) -> String {
    let Some(bpm) = bpm else {
        return String::new();
    };
    let rounded = (f64::from(bpm) * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 {
        format!("{rounded:.0}")
    } else {
        format!("{rounded:.1}")
    }
}

/// RANKING to whole stars. Traktor writes multiples of 51; anything else
/// rounds to the nearest star. 0 (or under half a star) is unrated.
pub(crate) fn stars_of(ranking: Option<i32>) -> usize {
    ranking.map_or(0, |r| {
        let stars = (f64::from(r) / 51.0).round().clamp(0.0, 5.0);
        // In 0..=5 by the clamp.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let stars = stars as usize;
        stars
    })
}

fn cmp_ignore_case(a: &str, b: &str) -> Ordering {
    a.to_uppercase().cmp(&b.to_uppercase())
}

fn text_key(f: &FileEntry, column: SortColumn) -> String {
    match column {
        SortColumn::Title => title_of(f),
        SortColumn::Artist => track_str(f, |t| t.artist.as_ref()),
        SortColumn::Release => f.release.clone().unwrap_or_default(),
        SortColumn::Folder => folder_of(f),
        SortColumn::Label => track_str(f, |t| t.label.as_ref()),
        SortColumn::Comment2 => track_str(f, |t| t.rating.as_ref()),
        SortColumn::Comment => track_str(f, |t| t.comment.as_ref()),
        _ => String::new(),
    }
}

/// Rows with a value first, then by it; "missing" rows keep their order last.
fn by<K: PartialOrd>(rows: &mut [Row], ascending: bool, key: impl Fn(&FileEntry) -> Option<K>) {
    rows.sort_by(|a, b| {
        let (ka, kb) = (key(a), key(b));
        match (&ka, &kb) {
            (Some(x), Some(y)) => {
                let o = x.partial_cmp(y).unwrap_or(Ordering::Equal);
                if ascending { o } else { o.reverse() }
            }
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
    });
}

fn sorted(files: &[Row], sort: Sort) -> Vec<Row> {
    let mut rows = files.to_vec();
    let Some(column) = sort.column else {
        return rows;
    };
    let asc = sort.ascending;
    match column {
        SortColumn::Index => rows.sort_by(|a, b| {
            let o = a.playlist_index.cmp(&b.playlist_index);
            if asc { o } else { o.reverse() }
        }),
        SortColumn::Length => by(&mut rows, asc, |f| {
            f.track.as_ref().and_then(|t| t.playtime_float)
        }),
        // By stars, not the raw 0-255 value: 60 and 51 are both one star.
        SortColumn::Rating => by(&mut rows, asc, |f| {
            Some(stars_of(f.ranking)).filter(|&s| s > 0)
        }),
        SortColumn::Bpm => by(&mut rows, asc, bpm_of),
        // Parsed, never lexical: "2023/10/10" sorts before "2023/3/12" as text.
        SortColumn::Added => by(&mut rows, asc, |f| {
            track_date::parse(f.track.as_ref().and_then(|t| t.import_date.as_deref()))
        }),
        _ => rows.sort_by(|a, b| {
            let (ka, kb) = (text_key(a, column), text_key(b, column));
            match (ka.is_empty(), kb.is_empty()) {
                (false, true) => Ordering::Less,
                (true, false) => Ordering::Greater,
                _ => {
                    let o = cmp_ignore_case(&ka, &kb);
                    if asc { o } else { o.reverse() }
                }
            }
        }),
    }
    rows
}

fn sort_key(uuid: &str) -> String {
    format!("playlist-sort:{uuid}")
}

fn columns_key(uuid: &str) -> String {
    format!("playlist-columns:v1:{uuid}")
}

fn load_sort(uuid: &str) -> Sort {
    let Some(raw) = browser::local_get(&sort_key(uuid)).filter(|r| !r.is_empty()) else {
        return DEFAULT_SORT;
    };
    if raw == "original" {
        return Sort {
            column: None,
            ascending: true,
        };
    }
    let parts: Vec<&str> = raw.split(':').collect();
    if let [column, dir] = parts.as_slice()
        && let Some(column) = SortColumn::parse(column)
    {
        return Sort {
            column: Some(column),
            ascending: *dir == "asc",
        };
    }
    DEFAULT_SORT
}

fn save_sort(uuid: &str, sort: Sort) {
    let value = match sort.column {
        None => "original".to_owned(),
        Some(c) => format!(
            "{}:{}",
            c.name(),
            if sort.ascending { "asc" } else { "desc" }
        ),
    };
    browser::local_set(&sort_key(uuid), &value);
}

fn default_visible() -> BTreeSet<&'static str> {
    DATA_COLUMNS
        .iter()
        .filter(|c| c.locked || c.default_visible)
        .map(|c| c.id)
        .collect()
}

/// `{ "folder": false, "label": true, ... }` for every toggleable column: a
/// column added later is simply absent and gets its own default.
fn load_columns(uuid: &str) -> BTreeSet<&'static str> {
    let mut visible = default_visible();
    let Some(raw) = browser::local_get(&columns_key(uuid)).filter(|r| !r.is_empty()) else {
        return visible;
    };
    let Ok(stored) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&raw)
    else {
        return visible; // corrupt: defaults
    };
    for column in DATA_COLUMNS.iter().filter(|c| !c.locked) {
        match stored.get(column.id).and_then(serde_json::Value::as_bool) {
            Some(true) => {
                visible.insert(column.id);
            }
            Some(false) => {
                visible.remove(column.id);
            }
            None => {}
        }
    }
    visible
}

fn save_columns(uuid: &str, visible: &BTreeSet<&'static str>) {
    // In the column order, as the .NET dictionary serialised it.
    let body = DATA_COLUMNS
        .iter()
        .filter(|c| !c.locked)
        .map(|c| format!("\"{}\":{}", c.id, visible.contains(c.id)))
        .collect::<Vec<_>>()
        .join(",");
    browser::local_set(&columns_key(uuid), &format!("{{{body}}}"));
}

fn is_visible(visible: &BTreeSet<&'static str>, column: &DataColumn) -> bool {
    column.locked || visible.contains(column.id)
}

/// Sorting by a column you cannot see gives an order with no visible reason,
/// so a hidden sorted column falls back to # (Traktor's order).
fn fall_back_from_hidden(sort: Sort, visible: &BTreeSet<&'static str>) -> Option<Sort> {
    let sorted = DATA_COLUMNS.iter().find(|c| Some(c.sort) == sort.column)?;
    (!is_visible(visible, sorted)).then_some(DEFAULT_SORT)
}

/// One row per playlist ENTRY, numbered as Traktor numbers them. Only
/// collection tracks are looked up in Drive.
async fn build_rows(
    c: &Collection,
    playlist: &NmlPlaylist,
    token: &str,
) -> Result<Vec<Row>, DriveError> {
    let entries: Vec<PlaylistEntry> = c.playlist_entries(&playlist.uuid).map_or_else(
        || {
            playlist
                .tracks
                .iter()
                .enumerate()
                .map(|(i, &t)| PlaylistEntry {
                    position: i32::try_from(i + 1).unwrap_or(i32::MAX),
                    key: String::new(),
                    kind: EntryKind::Track,
                    track: Some(t),
                    title: c.track(t).and_then(|t| t.title.clone()).unwrap_or_default(),
                })
                .collect()
        },
        <[PlaylistEntry]>::to_vec,
    );
    let to_resolve: Vec<tgd_core::nml::Track> = entries
        .iter()
        .filter(|e| e.kind == EntryKind::Track)
        .filter_map(|e| c.entry_track(e).cloned())
        .collect();
    // One FileEntry per track, in the order given.
    let mut resolved = drive::resolve_tracks(&to_resolve, token).await?.into_iter();
    let mut rows = Vec::with_capacity(entries.len());
    for entry in &entries {
        let track = c.entry_track(entry);
        let mut row = if entry.kind == EntryKind::Track && track.is_some() {
            resolved.next().unwrap_or_default()
        } else {
            FileEntry {
                track: track.cloned(),
                ..FileEntry::default()
            }
        };
        row.kind = entry.kind;
        row.entry_key.clone_from(&entry.key);
        row.entry_title.clone_from(&entry.title);
        row.playlist_index = entry.position;
        // What the parser does not read, from the same NML.
        row.ranking = c.ranking_of(row.track.as_ref());
        row.release = c.album_of(row.track.as_ref()).map(str::to_owned);
        rows.push(Rc::new(row));
    }
    Ok(rows)
}

#[derive(Clone, PartialEq)]
struct Loaded {
    name: Option<String>,
    files: Option<Rc<Vec<Row>>>,
    token: Option<String>,
    error: Option<String>,
}

#[component]
pub fn Playlist(uuid: String) -> Element {
    let mut loaded = use_signal(|| Loaded {
        name: None,
        files: None,
        token: None,
        error: None,
    });
    let mut sort = use_signal(|| DEFAULT_SORT);
    let mut visible = use_signal(default_visible);
    let mut expanded = use_signal(BTreeSet::<String>::new);
    let mut show_missing = use_signal(|| false);
    let shown = use_hook(|| Rc::new(RefCell::new(None::<String>)));
    let generation = use_hook(|| Rc::new(Cell::new(0_u64)));
    let render_watch = use_hook(|| Rc::new(Cell::new(None::<Stopwatch>)));

    // Leaving the page leaves the music playing, with its queue.
    let shown_on_drop = Rc::clone(&shown);
    use_drop(move || {
        if let Some(old) = shown_on_drop.borrow().as_deref() {
            player::withdraw_offer(old);
        }
    });

    let rw = Rc::clone(&render_watch);
    use_effect(use_reactive!(|uuid| {
        // Browsing never stops the music (ADR 20261018-63 §5.1): switching
        // playlists only withdraws the old page's rows.
        let previous = shown.borrow().clone();
        if let Some(old) = previous.filter(|o| *o != uuid) {
            player::withdraw_offer(&old);
        }
        *shown.borrow_mut() = Some(uuid.clone());
        generation.set(generation.get() + 1);
        let this_load = generation.get();
        let generation = Rc::clone(&generation);
        let rw = Rc::clone(&rw);

        let name = loaded.peek().name.clone();
        loaded.set(Loaded {
            name,
            files: None,
            token: None,
            error: None,
        });
        let total = Stopwatch::start();
        let mut s = load_sort(&uuid);
        let v = load_columns(&uuid);
        if let Some(fallback) = fall_back_from_hidden(s, &v) {
            s = fallback;
            save_sort(&uuid, s);
        }
        sort.set(s);
        visible.set(v);

        spawn(async move {
            let watch = Stopwatch::start();
            perf("switch.prefs", total, None);
            let c = match collection::get_collection().await {
                Ok(c) => c,
                Err(e) => {
                    fail(&uuid, e, loaded).await;
                    return;
                }
            };
            if generation.get() != this_load {
                return;
            }
            perf("switch.collection", watch, None);
            let Some(playlist) = c.playlist_by_uuid(&uuid).cloned() else {
                loaded.with_mut(|l| l.error = Some("Playlist not found.".to_owned()));
                return;
            };
            browser::set_title(&format!("{} · Cloud Booth", playlist.name));
            loaded.with_mut(|l| l.name = Some(playlist.name.clone()));

            let Some(token) = auth::get_token().await.filter(|t| !t.is_empty()) else {
                auth::handle_expired(Some(&format!("/playlist/{uuid}"))).await;
                return;
            };
            let rows_watch = Stopwatch::start();
            let rows = match build_rows(&c, &playlist, &token).await {
                Ok(r) => r,
                Err(e) => {
                    if generation.get() == this_load {
                        fail(&uuid, e, loaded).await;
                    }
                    return;
                }
            };
            if generation.get() != this_load {
                return;
            }
            perf(
                "switch.rows",
                rows_watch,
                Some(&format!("{} entries", rows.len())),
            );
            rw.set(Some(Stopwatch::start()));
            let count = |k: EntryKind| rows.iter().filter(|f| f.kind == k).count();
            let missing = rows
                .iter()
                .filter(|f| f.kind == EntryKind::Track && !f.is_playable())
                .count();
            browser::log(&format!(
                "[Playlist] {}: {} entries, {} separators, {missing} not in Drive, {} streaming, {} not in collection, {:.2}s",
                playlist.name,
                rows.len(),
                count(EntryKind::Separator),
                count(EntryKind::Streaming),
                count(EntryKind::NotInCollection),
                watch.elapsed_ms() / 1000.0
            ));
            player::offer_queue(&uuid, &sorted(&rows, *sort.peek()));
            loaded.set(Loaded {
                name: Some(playlist.name.clone()),
                files: Some(Rc::new(rows)),
                token: Some(token),
                error: None,
            });
        });
    }));

    // After each render that has rows: the resizers (idempotent; a column shown
    // through the picker gets its handle here) and the render timing.
    use_effect(move || {
        let _ = (visible.read().len(), sort());
        let count = loaded.read().files.as_ref().map_or(0, |f| f.len());
        if count == 0 {
            return;
        }
        let rw = Rc::clone(&render_watch);
        spawn(async move {
            browser::sleep(Duration::ZERO).await;
            if let Some(w) = rw.take() {
                perf("switch.render", w, Some(&format!("{count} rows")));
            }
            #[cfg(target_arch = "wasm32")]
            let _ = js::call_window(
                "initResizableTable",
                &[wasm_bindgen::JsValue::from_str("playlist-table")],
            )
            .await;
            // table-resize.js is put in the page at start (android/mod.rs).
            #[cfg(not(target_arch = "wasm32"))]
            crate::platform::native::run_script("window.initResizableTable?.('playlist-table');");
        });
    });

    // The player changes every second while a track plays; the page only shows
    // which rows are current and where a preview would start, so it re-renders
    // when one of those moves.
    let player_key = use_memo(move || {
        notify::watch_player();
        let l = loaded.read();
        let current = l.files.as_ref().map_or(String::new(), |files| {
            files
                .iter()
                .enumerate()
                .filter(|(_, f)| player::is_current_row(f))
                .map(|(i, _)| i.to_string())
                .collect::<Vec<_>>()
                .join(",")
        });
        format!(
            "{current}|{}|{}",
            player::current_file_id().unwrap_or_default(),
            player::preview_start_entry()
                .map(|e| e.playlist_index.to_string())
                .unwrap_or_default()
        )
    });
    let _ = player_key();

    let l = loaded.read().clone();
    if l.name.is_none() {
        browser::set_title("Playlist · Cloud Booth");
    }
    let s = sort();
    let vis = visible.read().clone();
    let visible_columns: Vec<&'static DataColumn> = DATA_COLUMNS
        .iter()
        .filter(|c| is_visible(&vis, c))
        .collect();
    let rows = l.files.as_ref().map(|f| sorted(f, s)).unwrap_or_default();

    let uuid_for_sort = uuid.clone();
    let sort_by = move |column: SortColumn| {
        let mut sort = sort;
        let current = *sort.peek();
        let next = if current.column != Some(column) {
            Sort {
                column: Some(column),
                ascending: true,
            }
        } else if current.ascending {
            Sort {
                column: Some(column),
                ascending: false,
            }
        } else {
            // Third click: back to Traktor's own order.
            Sort {
                column: None,
                ascending: false,
            }
        };
        sort.set(next);
        if let Some(files) = loaded.peek().files.clone() {
            player::offer_queue(&uuid_for_sort, &sorted(&files, next));
        }
        save_sort(&uuid_for_sort, next);
    };

    let uuid_for_columns = uuid.clone();
    let apply_fallback = move |v: &BTreeSet<&'static str>, mut sort: Signal<Sort>| {
        let current = *sort.peek();
        if let Some(fallback) = fall_back_from_hidden(current, v) {
            sort.set(fallback);
            // Playback follows the table order, so it follows this change too.
            if let Some(files) = loaded.peek().files.clone() {
                player::offer_queue(&uuid_for_columns, &sorted(&files, fallback));
            }
            save_sort(&uuid_for_columns, fallback);
        }
    };
    let uuid_toggle = uuid.clone();
    let fallback_toggle = apply_fallback.clone();
    let toggle_column = move |id: &'static str| {
        let Some(column) = DATA_COLUMNS.iter().find(|c| c.id == id) else {
            return;
        };
        if column.locked {
            return;
        }
        let mut v = visible.peek().clone();
        if !v.remove(id) {
            v.insert(id);
        }
        save_columns(&uuid_toggle, &v);
        visible.set(v.clone());
        fallback_toggle(&v, sort);
    };
    let uuid_reset = uuid.clone();
    let reset_columns = move |()| {
        let v = default_visible();
        visible.set(v.clone());
        browser::local_remove(&columns_key(&uuid_reset));
        apply_fallback(&v, sort);
    };

    let uuid_preview = uuid.clone();
    let start_preview = move |_| {
        if let Some(files) = loaded.peek().files.clone() {
            player::offer_queue(&uuid_preview, &sorted(&files, *sort.peek()));
        }
        spawn(player::start_preview());
    };

    let arrow = |c: SortColumn| {
        if s.column != Some(c) {
            ""
        } else if s.ascending {
            "▲"
        } else {
            "▼"
        }
    };
    let aria_sort = |c: SortColumn| {
        if s.column != Some(c) {
            "none"
        } else if s.ascending {
            "ascending"
        } else {
            "descending"
        }
    };

    let header = {
        let files = l.files.clone();
        let separator_count = files.as_ref().map_or(0, |f| {
            f.iter().filter(|r| r.kind == EntryKind::Separator).count()
        });
        let missing = files.as_ref().map_or(0, |f| {
            f.iter()
                .filter(|r| r.kind == EntryKind::Track && !r.is_playable())
                .count()
        });
        let streaming = files.as_ref().map_or(0, |f| {
            f.iter().filter(|r| r.kind == EntryKind::Streaming).count()
        });
        let not_in_collection = files.as_ref().map_or(0, |f| {
            f.iter()
                .filter(|r| r.kind == EntryKind::NotInCollection)
                .count()
        });
        let not_playable = missing + streaming + not_in_collection;
        let breakdown = [
            (missing, "no matching file in Drive"),
            (
                streaming,
                "streaming (Beatport/Beatsource), no file to play",
            ),
            (not_in_collection, "not in the collection.nml in Drive"),
        ]
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}"))
        .collect::<Vec<_>>()
        .join("\n");
        let any_playable = files
            .as_ref()
            .is_some_and(|f| f.iter().any(|r| r.is_playable()));
        let from = player::preview_start_entry();
        let what = "each track from its load cue to the end of its last exit loop, then the next (a loop within 30 s of the load cue is an entrance loop and is ignored)";
        let preview_title = match &from {
            None => format!("Play {what}"),
            Some(f) => {
                let here = if Some(&f.drive_file_id) == player::current_file_id().as_ref() {
                    " (the current track)"
                } else {
                    ""
                };
                format!("Preview from #{}{here}: {what}", f.playlist_index)
            }
        };
        let choices: Vec<Choice> = DATA_COLUMNS
            .iter()
            .map(|c| Choice {
                id: c.id,
                label: c.label,
                visible: is_visible(&vis, c),
                locked: c.locked,
            })
            .collect();
        let name = l.name.clone();
        rsx! {
            // The title gets the width: one line, cut with a tooltip only when it
            // truly does not fit. Counts sit small underneath.
            header { class: "playlist-header",
                span { class: "playlist-icon", aria_hidden: "true", "♫" }
                div { class: "playlist-heading",
                    h1 { class: "playlist-title", title: name.clone(), {name.clone().unwrap_or_else(|| "…".to_owned())} }
                    if let Some(files) = files.clone() {
                        // Every ENTRY counts, so this is the number Traktor shows.
                        span { class: "track-count", "data-track-count": "{files.len()}",
                            "{files.len()} "
                            if files.len() == 1 { "track" } else { "tracks" }
                            if separator_count > 0 {
                                span { "data-separator-count": "{separator_count}",
                                    " · {separator_count} "
                                    if separator_count == 1 { "separator" } else { "separators" }
                                }
                            }
                            if not_playable > 0 {
                                span {
                                    class: "not-playable-count",
                                    "data-not-playable": "{not_playable}",
                                    title: "{breakdown}",
                                    " · {not_playable} not playable"
                                }
                            }
                        }
                    }
                }
                div { class: "playlist-actions",
                    if any_playable {
                        // Gig preview walks the table down in its current sort
                        // (ADR 20261018-47).
                        button {
                            class: "preview-set-button",
                            "data-preview-set": "",
                            "data-preview-from": from.as_ref().map(|f| f.playlist_index.to_string()),
                            title: "{preview_title}",
                            aria_label: "Preview set",
                            onclick: crate::platform::on_ui(start_preview),
                            span { aria_hidden: "true", "▶" }
                            span { class: "button-label", " Preview set" }
                        }
                    }
                    if files.as_ref().is_some_and(|f| !f.is_empty()) {
                        ColumnPicker { columns: choices, on_toggle: toggle_column, on_reset: reset_columns }
                    }
                }
            }
        }
    };

    let body = if let Some(error) = l.error.clone() {
        rsx! {
            p { class: "state-message error", role: "alert", "{error}" }
        }
    } else if l.files.is_none() {
        rsx! {
            p { class: "state-message", "Loading tracks…" }
        }
    } else if rows.is_empty() {
        rsx! {
            p { class: "state-message", "This playlist is empty." }
        }
    } else {
        let files = l.files.clone().unwrap_or_default();
        let token = l.token.clone();
        let exp = expanded.read().clone();
        let missing: Vec<Row> = files
            .iter()
            .filter(|f| f.kind == EntryKind::Track && !f.is_playable())
            .cloned()
            .collect();
        let visible_count = visible_columns.len();
        // Only a playlist with recordings has anything in this column.
        let show_expand = files.iter().any(|f| is_expandable(f));
        let column_ids: Vec<&'static str> = visible_columns.iter().map(|c| c.id).collect();
        rsx! {
            div { class: "table-responsive",
                // data-legacy-cols: the column order of the old position-keyed
                // widths, so table-resize.js can carry them over to id keys once.
                table {
                    id: "playlist-table",
                    class: "table table-hover playlist-table",
                    style: table_style(&column_ids, show_expand),
                    "data-legacy-cols": "expand,play,index,title,artist,folder,label,comment2,comment,length,added",
                    thead {
                        tr {
                            if show_expand {
                                th { scope: "col", class: "col-expand", "data-col": "expand",
                                    span { class: "visually-hidden", "Set" }
                                }
                            }
                            th { scope: "col", class: "col-play", "data-col": "play",
                                span { class: "visually-hidden", "Play" }
                            }
                            th {
                                scope: "col",
                                class: "col-index sortable",
                                "data-col": "index",
                                aria_sort: aria_sort(SortColumn::Index),
                                onclick: {
                                    let sort_by = sort_by.clone();
                                    move |_| sort_by(SortColumn::Index)
                                },
                                span { class: "th-inner",
                                    span { class: "th-label", "#" }
                                    span { class: "sort-indicator", "{arrow(SortColumn::Index)}" }
                                }
                            }
                            // Keyed, so a <th> keeps its identity (and its resized
                            // width) when a column before it is hidden.
                            for column in visible_columns.iter() {
                                th {
                                    key: "{column.id}",
                                    scope: "col",
                                    class: column.header_class,
                                    "data-col": column.id,
                                    aria_sort: aria_sort(column.sort),
                                    onclick: {
                                        let c = column.sort;
                                        let sort_by = sort_by.clone();
                                        move |_| sort_by(c)
                                    },
                                    span { class: "th-inner",
                                        span { class: "th-label", title: column.label, "{column.label}" }
                                        span { class: "sort-indicator", "{arrow(column.sort)}" }
                                    }
                                }
                            }
                        }
                    }
                    tbody {
                        for (i, file) in rows.iter().enumerate() {
                            if file.kind == EntryKind::Separator {
                                // Keeps its place and its # but is never played.
                                tr {
                                    key: "{i}-{file.playlist_index}",
                                    class: "separator-row",
                                    "data-entry-kind": "separator",
                                    title: "{file.entry_key}",
                                    if show_expand {
                                        td { class: "col-expand" }
                                    }
                                    td { class: "col-play" }
                                    td { class: "col-index", "{file.playlist_index}" }
                                    td { colspan: "{visible_count}", class: "separator-cell",
                                        span { class: "separator-rule", aria_hidden: "true" }
                                        span { class: "separator-label", {separator_label(Some(&file.entry_title))} }
                                        span { class: "separator-rule", aria_hidden: "true" }
                                    }
                                }
                            } else {
                                TrackRow {
                                    key: "{i}-{file.playlist_index}",
                                    file: RowRef(Rc::clone(file)),
                                    token: token.clone(),
                                    columns: column_ids.clone(),
                                    show_expand,
                                    open: exp.contains(&file.drive_file_id),
                                    current: player::is_current_row(file),
                                    on_toggle_set: move |id: String| {
                                        expanded.with_mut(|e| {
                                            if !e.remove(&id) {
                                                e.insert(id);
                                            }
                                        });
                                    },
                                }
                            }
                        }
                    }
                }
            }
            if !missing.is_empty() {
                div { class: "missing-list",
                    button { class: "link-button small", onclick: move |_| show_missing.toggle(),
                        "{missing.len()} of {files.len()} tracks "
                        if missing.len() == 1 { "has" } else { "have" }
                        " no matching file in Drive "
                        if show_missing() { "▾" } else { "▸" }
                    }
                    if show_missing() {
                        ul {
                            for file in missing.iter() {
                                li {
                                    span { class: "missing-name",
                                        {file.track.as_ref().and_then(|t| t.title.clone()).unwrap_or_else(|| browser::file_name(path_of(file)).to_owned())}
                                    }
                                    span { class: "missing-path", "{path_of(file)}" }
                                }
                            }
                        }
                        p { class: "missing-hint",
                            "These are in the Traktor collection but not in Drive under that filename — usually a local-only recording, or a file renamed or moved since Traktor indexed it."
                        }
                    }
                }
            }
        }
    };

    rsx! {
        {header}
        {body}
    }
}

async fn fail(uuid: &str, e: DriveError, mut loaded: Signal<Loaded>) {
    if let DriveError::Auth(_) = e {
        errors::report("Google rejected the access token", Some(e.describe()));
        auth::handle_expired(Some(&format!("/playlist/{uuid}"))).await;
    } else {
        loaded.with_mut(|l| l.error = Some(e.to_string()));
        errors::report("Could not load this playlist", Some(e.describe()));
    }
}

/// One track row (and its set detail). A component of its own so a player
/// change re-renders only the rows whose "current" flag moved.
#[component]
fn TrackRow(
    file: RowRef,
    token: Option<String>,
    columns: Vec<&'static str>,
    show_expand: bool,
    open: bool,
    current: bool,
    on_toggle_set: EventHandler<String>,
) -> Element {
    let f = Rc::clone(&file.0);
    let missing = !f.is_playable();
    let expandable = is_expandable(&f);
    let color = collection::loaded().and_then(|c| c.color_of(f.track.as_ref()));
    let color_name = color
        .and_then(|c| usize::try_from(c).ok())
        .and_then(|c| COLOR_NAMES.get(c).copied())
        .filter(|n| !n.is_empty());
    let title = Some(path_of(&f).to_owned())
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| f.entry_key.clone());
    let columns: Vec<&'static DataColumn> = columns
        .iter()
        .filter_map(|id| DATA_COLUMNS.iter().find(|c| c.id == *id))
        .collect();
    let id = f.drive_file_id.clone();
    let column_count = columns.len();

    rsx! {
        tr {
            class: if current { "currently-playing" } else { "" },
            title: "{title}",
            "data-entry-kind": kind_attribute(&f),
            if show_expand {
                td { class: "col-expand",
                    if expandable {
                        button {
                            class: if open { "expander open" } else { "expander " },
                            title: if open { "Hide the playlist for this set" } else { "Show the playlist for this set" },
                            aria_expanded: if open { "true" } else { "false" },
                            onclick: crate::platform::on_ui(move |_| on_toggle_set.call(id.clone())),
                            "▸"
                        }
                    }
                }
            }
            td { class: "col-play",
                if missing {
                    span { class: "missing-marker", title: not_playable_reason(&f), "—" }
                } else {
                    AudioTrack { file: file.clone(), token: token.clone() }
                }
            }
            // Traktor shows its track color as a swatch: here a bar down the
            // left of the index cell.
            td {
                class: match color {
                    Some(c) => format!("col-index track-color-{c}"),
                    None => "col-index ".to_owned(),
                },
                "data-track-color": color.map(|c| c.to_string()),
                title: color_name.map(|n| format!("Color: {n}")),
                "{f.playlist_index}"
            }
            for column in columns {
                match column.render {
                    Render::Title => {
                        let marker = marker_text(&f);
                        rsx! {
                            td { key: "{column.id}", class: column.cell_class,
                                // Marker first: the title cell truncates with an
                                // ellipsis, and the marker must stay visible.
                                span {
                                    if let Some(marker) = marker {
                                        span {
                                            class: "entry-marker",
                                            "data-entry-marker": kind_attribute(&f),
                                            title: not_playable_reason(&f),
                                            "{marker}"
                                        }
                                    }
                                    {title_of(&f)}
                                }
                            }
                        }
                    }
                    Render::Rating => {
                        let stars = stars_of(f.ranking);
                        let label = format!("{stars} of 5 stars");
                        rsx! {
                            td { key: "{column.id}", class: column.cell_class,
                                // Nothing at all when unrated, so it reads as blank.
                                if stars > 0 {
                                    span {
                                        class: "rating-stars",
                                        role: "img",
                                        aria_label: "{label}",
                                        title: "{label}",
                                        "data-stars": "{stars}",
                                        span { class: "rating-filled", {"★".repeat(stars)} }
                                        span { class: "rating-empty", {"★".repeat(5 - stars)} }
                                    }
                                }
                            }
                        }
                    }
                    Render::Text => rsx! {
                        td { key: "{column.id}", class: column.cell_class, {(column.value)(&f)} }
                    },
                }
            }
        }
        if expandable && open {
            tr { class: "set-detail-row",
                td { colspan: "{FIXED_COLUMN_COUNT + usize::from(show_expand) + column_count}",
                    SetDetail { recording: file.clone(), token: token.clone() }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bpm_and_stars() {
        assert_eq!(format_bpm(Some(128.000_06)), "128");
        assert_eq!(format_bpm(Some(127.53)), "127.5");
        assert_eq!(format_bpm(None), "");
        assert_eq!(stars_of(Some(51)), 1);
        assert_eq!(stars_of(Some(60)), 1);
        assert_eq!(stars_of(Some(255)), 5);
        assert_eq!(stars_of(Some(20)), 0);
    }

    #[test]
    fn table_style_follows_the_columns_shown() {
        let default = [
            "title", "artist", "label", "comment2", "comment", "rating", "bpm", "length", "added",
        ];
        assert_eq!(
            table_style(&default, false),
            "min-width: 996px; --title-width: 21%"
        );
        assert_eq!(
            table_style(&default, true),
            "min-width: 1026px; --title-width: 21%"
        );
        assert_eq!(
            table_style(&["title", "artist", "length"], false),
            "min-width: 462px; --title-width: 39%"
        );
        assert_eq!(
            table_style(&["title"], false),
            "min-width: 288px; --title-width: auto"
        );
    }

    #[test]
    fn sort_names_round_trip() {
        for c in SortColumn::ALL {
            assert_eq!(SortColumn::parse(c.name()), Some(c));
        }
        assert_eq!(SortColumn::parse("Comment2"), Some(SortColumn::Comment2));
        assert_eq!(SortColumn::parse("nope"), None);
    }
}
