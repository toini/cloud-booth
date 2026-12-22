//! `Components/SetDetail.razor`: under a recorded set's row, the playlist it was
//! played from. Nothing here plays.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::LazyLock;

use dioxus::prelude::*;
use tgd_core::models::playlist_entry::separator_label;
use tgd_core::models::{EntryKind, PlaylistEntry, track_date, track_time};
use tgd_core::nml::{Collection, Playlist, Track};
use tgd_core::set_matcher::{SetMatcher, override_storage_key};

use crate::browser;
use crate::services::collection;
use crate::services::player::RowRef;

static RECORDING_DATE: LazyLock<Option<regex::Regex>> =
    LazyLock::new(|| regex::Regex::new(r"(20\d{2})-\d{1,2}-\d{1,2}").ok());

fn kind_attribute(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::Streaming => "streaming",
        EntryKind::NotInCollection => "not-in-collection",
        EntryKind::Separator => "separator",
        EntryKind::Track => "track",
    }
}

fn marker_text(kind: EntryKind) -> Option<&'static str> {
    match kind {
        EntryKind::Streaming => Some("streaming"),
        EntryKind::NotInCollection => Some("not in collection"),
        _ => None,
    }
}

/// Prefer the date in the filename ("C4 2026-08-16") over the import date,
/// which is when Traktor indexed it rather than when it was played.
fn recording_year(file_name: &str, track: Option<&Track>) -> Option<i32> {
    if let Some(year) = RECORDING_DATE
        .as_ref()
        .and_then(|r| r.captures(file_name))
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse().ok())
    {
        return Some(year);
    }
    use chrono::Datelike;
    track_date::parse(track.and_then(|t| t.import_date.as_deref())).map(|d| d.year())
}

#[derive(Clone, PartialEq)]
struct Row {
    position: i32,
    kind: EntryKind,
    title: String,
    artist: Option<String>,
    time: String,
}

fn rows_of(c: &Collection, playlist: Option<&Playlist>) -> Vec<Row> {
    let Some(playlist) = playlist else {
        return Vec::new();
    };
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
    entries
        .iter()
        .map(|e| {
            let track = c.entry_track(e);
            let title = track
                .and_then(|t| t.title.clone())
                .filter(|t| !t.is_empty())
                .or_else(|| Some(e.title.clone()).filter(|t| !t.is_empty()))
                .unwrap_or_else(|| {
                    browser::file_name(track.map_or("", |t| t.path.as_str())).to_owned()
                });
            Row {
                position: e.position,
                kind: e.kind,
                title: if e.kind == EntryKind::Separator {
                    separator_label(Some(&e.title))
                } else {
                    title
                },
                artist: track
                    .and_then(|t| t.artist.clone())
                    .filter(|a| !a.is_empty()),
                time: track_time::format(track.and_then(|t| t.playtime_float)),
            }
        })
        .collect()
}

#[derive(Clone)]
struct Model {
    collection: Rc<Collection>,
    file_name: String,
    year: Option<i32>,
    /// (uuid, label) of the suggested and all other playlists.
    candidates: Vec<(String, String)>,
    others: Vec<(String, String)>,
}

#[component]
pub fn SetDetail(recording: RowRef, token: Option<String>) -> Element {
    let _ = token;
    let recording_id = recording.0.drive_file_id.clone();
    let rec = Rc::clone(&recording.0);
    let model = use_resource(move || {
        let rec = Rc::clone(&rec);
        async move {
            let c = collection::get_collection().await.ok()?;
            let file_name =
                browser::file_name(rec.track.as_ref().map_or("", |t| t.path.as_str())).to_owned();
            let year = recording_year(&file_name, rec.track.as_ref());
            let matcher = SetMatcher::new(&c);
            // Traktor's entry count, as the table header shows it, not the
            // parser's tracks (which drop separators and unresolved entries).
            let counts: HashMap<&str, usize> = c
                .all_playlists()
                .filter_map(|p| {
                    c.playlist_entries(&p.uuid)
                        .map(|l| (p.uuid.as_str(), l.len()))
                })
                .collect();
            let label = |p: &Playlist| {
                let n = counts
                    .get(p.uuid.as_str())
                    .copied()
                    .unwrap_or(p.tracks.len());
                (p.uuid.clone(), format!("{} ({n})", p.name))
            };
            let suggested = matcher.candidates(&file_name, year);
            let candidates: Vec<(String, String)> = suggested.iter().map(|p| label(p)).collect();
            let others = matcher
                .all_playlists()
                .into_iter()
                .filter(|p| suggested.iter().all(|c| c.uuid != p.uuid))
                .map(label)
                .collect();
            Some(Model {
                collection: Rc::clone(&c),
                file_name,
                year,
                candidates,
                others,
            })
        }
    });

    let override_key = override_storage_key(&recording_id);
    let mut picked = use_signal(|| browser::local_get(&override_key).filter(|v| !v.is_empty()));

    let Some(Some(model)) = model.read().clone() else {
        return rsx! {
            div { class: "set-detail",
                p { class: "state-message", "Matching this recording to a playlist…" }
            }
        };
    };

    let c = &model.collection;
    let matcher = SetMatcher::new(c);
    let selected = matcher.resolve(&model.file_name, picked().as_deref(), model.year);
    let selected_uuid = selected.map(|p| p.uuid.clone()).unwrap_or_default();
    let rows = rows_of(c, selected);
    let separators = rows
        .iter()
        .filter(|r| r.kind == EntryKind::Separator)
        .count();
    let is_override = picked().is_some();
    let select_id = format!("set-pick-{recording_id}");

    let key_for_pick = override_key.clone();
    let on_pick = move |e: Event<FormData>| {
        let uuid = e.value();
        if uuid.is_empty() {
            browser::local_remove(&key_for_pick);
            picked.set(None);
        } else {
            browser::local_set(&key_for_pick, &uuid);
            picked.set(Some(uuid));
        }
    };
    let key_for_clear = override_key.clone();
    let clear_pick = move |_| {
        browser::local_remove(&key_for_clear);
        picked.set(None);
    };

    rsx! {
        div { class: "set-detail",
            div { class: "set-detail-head",
                label { r#for: "{select_id}", "Playlist for this set" }
                select { id: "{select_id}", value: "{selected_uuid}", onchange: crate::platform::on_ui(on_pick),
                    option { value: "", selected: selected_uuid.is_empty(), "— none —" }
                    if !model.candidates.is_empty() {
                        optgroup { label: "Suggested",
                            for (uuid, label) in model.candidates.iter() {
                                option { value: "{uuid}", selected: *uuid == selected_uuid, "{label}" }
                            }
                        }
                    }
                    optgroup { label: "All playlists",
                        for (uuid, label) in model.others.iter() {
                            option { value: "{uuid}", selected: *uuid == selected_uuid, "{label}" }
                        }
                    }
                }
                if selected.is_some() {
                    span { class: "set-detail-count",
                        "{rows.len()} "
                        if rows.len() == 1 { "track" } else { "tracks" }
                        if separators > 0 {
                            span {
                                " · {separators} "
                                if separators == 1 { "separator" } else { "separators" }
                            }
                        }
                    }
                }
                if is_override {
                    button {
                        class: "link-button small",
                        title: "Go back to the automatic match",
                        onclick: crate::platform::on_ui(clear_pick),
                        "reset"
                    }
                }
            }
            if selected.is_none() {
                p { class: "state-message subtle",
                    "No playlist matched this recording. Pick one above — the choice is remembered."
                }
            } else if rows.is_empty() {
                p { class: "state-message subtle", "That playlist is empty." }
            } else {
                // The same entries as the playlist table, so the numbers and the
                // separators match it row for row.
                ol { class: "set-tracklist",
                    for row in rows.iter() {
                        if row.kind == EntryKind::Separator {
                            li {
                                value: "{row.position}",
                                class: "set-separator",
                                "data-entry-kind": "separator",
                                "data-position": "{row.position}",
                                span { class: "separator-label", "{row.title}" }
                            }
                        } else {
                            li {
                                value: "{row.position}",
                                class: if row.kind == EntryKind::Track { "" } else { "set-unresolved" },
                                "data-entry-kind": kind_attribute(row.kind),
                                "data-position": "{row.position}",
                                if let Some(marker) = marker_text(row.kind) {
                                    span { class: "entry-marker", "{marker}" }
                                }
                                span { class: "set-track-title", "{row.title}" }
                                if let Some(artist) = row.artist.clone() {
                                    span { class: "set-track-artist", "{artist}" }
                                }
                                span { class: "set-track-time", "{row.time}" }
                            }
                        }
                    }
                }
            }
        }
    }
}
