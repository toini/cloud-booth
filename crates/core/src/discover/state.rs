//! `DiscoverState`: the fold of every device's event log in the Drive
//! appDataFolder (ADR 20261025-54 §8). Each log is append-only and each device
//! writes only its own file, so devices never overwrite each other. State is the
//! fold of all events, the later one winning field by field. Also the JSONL log
//! format (`DiscoverStore.Serialize` and `Parse`).

use std::collections::HashSet;

use chrono::{Months, NaiveDate};
use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};

use super::crates::{Crate, CrateItem, CrateResolution, CrateStatus, crate_of};
use super::names;
use super::release_match::ReleaseMatch;
use super::seed_finder::{SeedKind, SeedOrigin};
use crate::text::{cmp_ignore_case, is_null_or_white_space, lower_invariant, upper_invariant};
use crate::time::{DateTimeOffset, parse_iso_date};

/// One line of a device's event log. JSON names are short and fixed; nulls are left out.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct DiscoverEvent {
    /// seed-add, seed-remove, seed-url, watermark, track, release-heard, starter,
    /// stop-name, crate-add, crate-rename, crate-remove, crate-item, crate-item-remove, crate-resolve.
    #[serde(rename = "t")]
    pub r#type: String,
    pub at: DateTimeOffset,
    #[serde(rename = "dev", default)]
    pub device: String,
    #[serde(rename = "n", default)]
    pub seq: i64,

    // Seeds
    #[serde(rename = "seed", default, skip_serializing_if = "Option::is_none")]
    pub seed_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<SeedKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<SeedOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub month: Option<String>,
    /// On seed-url: Toni marked the seed as having no Bandcamp page, so a refresh skips it on purpose.
    #[serde(rename = "nobc", default, skip_serializing_if = "Option::is_none")]
    pub not_on_bandcamp: Option<bool>,

    // Tracks
    #[serde(rename = "track", default, skip_serializing_if = "Option::is_none")]
    pub track_key: Option<String>,
    #[serde(rename = "release", default, skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(rename = "rtitle", default, skip_serializing_if = "Option::is_none")]
    pub release_title: Option<String>,
    #[serde(rename = "rdate", default, skip_serializing_if = "Option::is_none")]
    pub release_date: Option<NaiveDate>,
    /// Catalogue number of a heard release, for matching it across stores.
    #[serde(rename = "cat", default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass1: Option<Pass1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Decision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bought: Option<bool>,
    /// Clears pass1, rating and decision: the undo of a mis-tap. "Heard" stays (ADR §4.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clear: Option<bool>,

    // Crates
    #[serde(rename = "crate", default, skip_serializing_if = "Option::is_none")]
    pub crate_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uploader: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pos: Option<i32>,
    #[serde(rename = "res", default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<CrateResolution>,
}

impl DiscoverEvent {
    /// An event of this type at this time, every other field empty.
    #[must_use]
    pub fn new(r#type: &str, at: DateTimeOffset) -> Self {
        Self {
            r#type: r#type.to_owned(),
            at,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Pass1 {
    Skip,
    Maybe,
    Like,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Decision {
    Buy,
    Skip,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Seed {
    pub key: String,
    pub kind: SeedKind,
    pub name: String,
    pub genre: String,
    pub origin: SeedOrigin,
    pub reason: Option<String>,
    pub bandcamp_url: Option<String>,
    /// Toni said this seed has no Bandcamp page (an artist on SoundCloud only, say).
    /// Refresh skips it and says why, instead of reporting a missing URL.
    pub not_on_bandcamp: bool,
    /// "Heard everything through this month", YYYY-MM (or a day). Only ever moves forward.
    pub watermark: Option<String>,
    pub added_at: DateTimeOffset,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TrackState {
    pub key: String,
    pub release_url: Option<String>,
    pub track_url: Option<String>,
    pub artist: Option<String>,
    pub title: Option<String>,
    pub label: Option<String>,
    pub release_title: Option<String>,
    pub release_date: Option<NaiveDate>,
    pub genre: Option<String>,
    /// Heard is permanent and separate from the verdict (ADR §4.3).
    pub heard: bool,
    pub pass1: Option<Pass1>,
    pub rating: Option<i32>,
    pub decision: Option<Decision>,
    pub note: Option<String>,
    pub bought: bool,
    pub decided_at: DateTimeOffset,
}

impl TrackState {
    #[must_use]
    pub fn new(key: &str) -> Self {
        Self {
            key: key.to_owned(),
            ..Self::default()
        }
    }
}

/// A set of strings compared as `StringComparer.OrdinalIgnoreCase` does; keeps the first spelling.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IgnoreCaseSet {
    by_folded: IndexMap<String, String>,
}

impl IgnoreCaseSet {
    pub fn insert(&mut self, value: &str) -> bool {
        let folded = upper_invariant(value);
        if self.by_folded.contains_key(&folded) {
            return false;
        }
        self.by_folded.insert(folded, value.to_owned());
        true
    }

    #[must_use]
    pub fn contains(&self, value: &str) -> bool {
        self.by_folded.contains_key(&upper_invariant(value))
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.by_folded.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_folded.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.by_folded.values().map(String::as_str)
    }
}

/// The fold. Rebuilt from all logs on load, then updated event by event.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DiscoverState {
    pub seeds: IndexMap<String, Seed>,
    pub tracks: IndexMap<String, TrackState>,
    pub heard_releases: IgnoreCaseSet,
    /// Names Toni removed from proposals ("never suggest"), normalised.
    pub stop_names: IndexSet<String>,
    /// Heard releases as store-independent keys, so the same release on another store is heard too.
    pub heard_release_matches: Vec<ReleaseMatch>,
    /// Named lists of tracks inside a genre, apart from its seed queue (ADR "Crates").
    pub crates: IndexMap<String, Crate>,
    /// Versions of the starter list already applied to this log (never applied twice).
    pub starter_versions: IndexSet<String>,
}

impl DiscoverState {
    /// A release is heard by its URL, or by matching a heard release from another store.
    #[must_use]
    pub fn is_release_heard(
        &self,
        url: &str,
        title: Option<&str>,
        label: Option<&str>,
        artist: Option<&str>,
    ) -> bool {
        self.heard_releases.contains(url)
            || (!self.heard_release_matches.is_empty()
                && ReleaseMatch::from(title, label, artist, None)
                    .is_some_and(|m| self.heard_release_matches.iter().any(|h| h.matches(&m))))
    }

    /// A genre's crates, oldest first, then by name.
    #[must_use]
    pub fn crates_of(&self, genre: &str) -> Vec<&Crate> {
        let mut crates: Vec<&Crate> = self.crates.values().filter(|c| c.genre == genre).collect();
        crates.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| cmp_ignore_case(&a.name, &b.name))
        });
        crates
    }

    /// Canonical track URLs of every heard track. A track known only by its URL
    /// (the starter list) has a `url:` key until its page is read, and must still
    /// never be queued (ADR §4.3).
    #[must_use]
    pub fn heard_track_urls(&self) -> HashSet<String> {
        self.tracks
            .values()
            .filter_map(|t| t.track_url.as_deref())
            .map(track_url_key)
            .collect()
    }

    /// Folds events in time order, then device, then sequence number.
    #[must_use]
    pub fn fold(events: &[DiscoverEvent]) -> Self {
        let mut ordered: Vec<&DiscoverEvent> = events.iter().collect();
        ordered.sort_by(|a, b| {
            a.at.cmp(&b.at)
                .then_with(|| a.device.cmp(&b.device))
                .then(a.seq.cmp(&b.seq))
        });
        let mut state = Self::default();
        for e in ordered {
            state.apply(e);
        }
        state
    }

    #[allow(clippy::too_many_lines)] // one arm per event type, as in the C# switch
    pub fn apply(&mut self, e: &DiscoverEvent) {
        match e.r#type.as_str() {
            "seed-add" => {
                let (Some(key), Some(kind), Some(name), Some(genre)) =
                    (&e.seed_key, e.kind, &e.name, &e.genre)
                else {
                    return;
                };
                if let Some(existing) = self.seeds.get_mut(key) {
                    // Re-adding keeps the stronger origin ("eti lisää" beats a top list).
                    if let Some(o) = e.origin
                        && o < existing.origin
                    {
                        existing.origin = o;
                        existing.reason = e.reason.clone().or_else(|| existing.reason.take());
                    }
                    if existing.bandcamp_url.is_none() {
                        existing.bandcamp_url.clone_from(&e.url);
                    }
                } else {
                    self.seeds.insert(
                        key.clone(),
                        Seed {
                            key: key.clone(),
                            kind,
                            name: name.clone(),
                            genre: genre.clone(),
                            origin: e.origin.unwrap_or(SeedOrigin::Manual),
                            reason: e.reason.clone(),
                            bandcamp_url: e.url.clone(),
                            not_on_bandcamp: false,
                            watermark: None,
                            added_at: e.at,
                        },
                    );
                }
            }

            "seed-remove" => {
                if let Some(key) = &e.seed_key {
                    self.seeds.shift_remove(key);
                }
            }

            "seed-url" => {
                if let Some(s) = e.seed_key.as_ref().and_then(|k| self.seeds.get_mut(k)) {
                    s.bandcamp_url = e.url.clone().filter(|u| !is_null_or_white_space(Some(u)));
                    s.not_on_bandcamp = s.bandcamp_url.is_none() && e.not_on_bandcamp == Some(true);
                }
            }

            "watermark" => {
                if let Some(w) = e.seed_key.as_ref().and_then(|k| self.seeds.get_mut(k)) {
                    // Imports and "heard through" only raise it; Toni editing the
                    // field by hand (clear) may also lower or remove it.
                    if e.clear == Some(true) {
                        w.watermark = e.month.clone().filter(|m| is_watermark(Some(m)));
                    } else if let Some(raised) = last_day(e.month.as_deref())
                        && last_day(w.watermark.as_deref()).is_none_or(|current| raised > current)
                    {
                        w.watermark.clone_from(&e.month);
                    }
                }
            }

            "release-heard" => {
                if let Some(url) = &e.release_url {
                    self.heard_releases.insert(url);
                    if let Some(m) = ReleaseMatch::from(
                        e.release_title.as_deref(),
                        e.label.as_deref(),
                        e.artist.as_deref(),
                        e.catalog.as_deref(),
                    ) {
                        self.heard_release_matches.push(m);
                    }
                }
            }

            "starter" => {
                if let Some(name) = &e.name {
                    self.starter_versions.insert(name.clone());
                }
            }

            "stop-name" => {
                if let Some(name) = &e.name {
                    self.stop_names.insert(names::normalize(Some(name)));
                }
            }

            "crate-add" => {
                if let (Some(id), Some(name), Some(genre)) = (&e.crate_id, &e.name, &e.genre)
                    && !self.crates.contains_key(id)
                {
                    self.crates.insert(
                        id.clone(),
                        Crate {
                            id: id.clone(),
                            name: name.clone(),
                            genre: genre.clone(),
                            note: e.note.clone(),
                            created_at: e.at,
                            items: Vec::new(),
                        },
                    );
                }
            }

            "crate-rename" => {
                if let Some(name) = e
                    .name
                    .as_deref()
                    .filter(|n| !is_null_or_white_space(Some(n)))
                    && let Some(renamed) =
                        e.crate_id.as_ref().and_then(|id| self.crates.get_mut(id))
                {
                    renamed.name = name.trim().to_owned();
                }
            }

            "crate-remove" => {
                if let Some(id) = &e.crate_id {
                    self.crates.shift_remove(id);
                }
            }

            "crate-item" => {
                let (Some(crate_id), Some(key)) = (&e.crate_id, &e.track_key) else {
                    return;
                };
                let Some(c) = self.crates.get_mut(crate_id) else {
                    return;
                };
                if let Some(item) = c.items.iter_mut().find(|i| &i.key == key) {
                    if let Some(a) = &e.artist {
                        item.artist.clone_from(a);
                    }
                    if let Some(t) = &e.title {
                        item.title.clone_from(t);
                    }
                    item.uploader = e.uploader.clone().or_else(|| item.uploader.take());
                    item.release = e.release_title.clone().or_else(|| item.release.take());
                    item.note = e.note.clone().or_else(|| item.note.take());
                    item.link = e.url.clone().or_else(|| item.link.take());
                } else if let (Some(artist), Some(title)) = (&e.artist, &e.title) {
                    let pos = e
                        .pos
                        .unwrap_or_else(|| i32::try_from(c.items.len()).unwrap_or(i32::MAX));
                    c.items.push(CrateItem {
                        key: key.clone(),
                        crate_id: crate_id.clone(),
                        artist: artist.clone(),
                        title: title.clone(),
                        uploader: e.uploader.clone(),
                        release: e.release_title.clone(),
                        note: e.note.clone(),
                        link: e.url.clone(),
                        pos,
                        resolution: None,
                    });
                    c.items.sort_by_key(|i| i.pos);
                }
            }

            "crate-item-remove" => {
                if let (Some(crate_id), Some(key)) = (&e.crate_id, &e.track_key)
                    && let Some(from) = self.crates.get_mut(crate_id)
                {
                    from.items.retain(|i| &i.key != key);
                }
            }

            "crate-resolve" => {
                let Some(key) = e.track_key.as_deref() else {
                    return;
                };
                let Some(owner) = crate_of(Some(key)).and_then(|id| self.crates.get_mut(id)) else {
                    return;
                };
                let Some(resolved) = owner.items.iter_mut().find(|i| i.key == key) else {
                    return;
                };
                // A shipped research result never replaces what Toni found, pasted or
                // picked himself, even when his event reached this log from another device first.
                if e.resolution.as_ref().and_then(|r| r.via.as_deref()) == Some("research")
                    && !research_may_resolve(resolved.resolution.as_ref())
                {
                    return;
                }
                resolved.resolution = if e.clear == Some(true) {
                    None
                } else {
                    e.resolution.clone()
                };
            }

            "track" => {
                let Some(key) = &e.track_key else { return };
                let t = self
                    .tracks
                    .entry(key.clone())
                    .or_insert_with(|| TrackState::new(key));
                let keep = |new: &Option<String>, old: &mut Option<String>| {
                    if new.is_some() {
                        old.clone_from(new);
                    }
                };
                keep(&e.release_url, &mut t.release_url);
                keep(&e.url, &mut t.track_url);
                keep(&e.artist, &mut t.artist);
                keep(&e.title, &mut t.title);
                keep(&e.label, &mut t.label);
                keep(&e.release_title, &mut t.release_title);
                if e.release_date.is_some() {
                    t.release_date = e.release_date;
                }
                keep(&e.genre, &mut t.genre);
                t.heard = true;
                if e.clear == Some(true) {
                    t.pass1 = None;
                    t.rating = None;
                    t.decision = None;
                }
                if let Some(p) = e.pass1 {
                    t.pass1 = Some(p);
                }
                if let Some(r) = e.rating {
                    t.rating = if (1..=5).contains(&r) { Some(r) } else { None };
                }
                if let Some(d) = e.decision {
                    t.decision = Some(d);
                }
                if let Some(note) = &e.note {
                    t.note = if note.is_empty() {
                        None
                    } else {
                        Some(note.clone())
                    };
                }
                if let Some(b) = e.bought {
                    t.bought = b;
                }
                t.decided_at = e.at;
            }

            _ => {}
        }
    }
}

/// Key of a track known only by URL: "url:https://x.bandcamp.com/track/slug".
#[must_use]
pub fn url_track_key(track_url: &str) -> String {
    format!("url:{}", track_url_key(track_url))
}

/// A track URL as a comparison key: trimmed, lower case, https, no query or fragment, no trailing slash.
#[must_use]
pub fn track_url_key(url: &str) -> String {
    let s = lower_invariant(url.trim()).replace("http://", "https://");
    let end = s.find(['?', '#']).unwrap_or(s.len());
    s[..end].trim_end_matches('/').to_owned()
}

/// Whether a shipped research result may resolve an item: nothing yet, or only an
/// automatic lookup that came to nothing. Never over a find, a paste or a pick.
#[must_use]
pub fn research_may_resolve(current: Option<&CrateResolution>) -> bool {
    current.is_none_or(|c| {
        let via = c.via.as_deref();
        (c.status != CrateStatus::Found && !matches!(via, Some("pasted" | "picked")))
            || via == Some("research")
    })
}

#[must_use]
pub fn is_month(month: Option<&str>) -> bool {
    month.is_some_and(|m| m.len() == 7 && parse_iso_date(&format!("{m}-01")).is_some())
}

/// A watermark is a month ("2023-06", OneNote's precision) or a day ("2026-10-25").
#[must_use]
pub fn is_watermark(value: Option<&str>) -> bool {
    last_day(value).is_some()
}

/// The last day a watermark covers: the day itself, or a month's last day.
#[must_use]
pub fn last_day(watermark: Option<&str>) -> Option<NaiveDate> {
    let w = watermark?;
    if w.len() == 10
        && let Some(day) = parse_iso_date(w)
    {
        return Some(day);
    }
    if is_month(Some(w)) {
        let first = parse_iso_date(&format!("{w}-01"))?;
        return first.checked_add_months(Months::new(1))?.pred_opt();
    }
    None
}

/// True when a release dated `date` is at or before the seed's watermark.
#[must_use]
pub fn before_watermark(date: Option<NaiveDate>, watermark: Option<&str>) -> bool {
    match (date, last_day(watermark)) {
        (Some(d), Some(last)) => d <= last,
        _ => false,
    }
}

/// The log file's text: one event per line (`DiscoverStore.Serialize`).
#[must_use]
pub fn serialize_log(events: &[DiscoverEvent]) -> String {
    let mut out = String::new();
    for e in events {
        if let Ok(line) = serde_json::to_string(e) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

/// The events of a log file. One bad line costs one event, not the log (`DiscoverStore.Parse`).
#[must_use]
pub fn parse_log(jsonl: &str) -> Vec<DiscoverEvent> {
    jsonl
        .split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    //! DiscoverStateTests (DiscoverLogicTests.cs) and WatermarkTests (StarterAndMatchTests.cs).
    use super::*;

    fn t0() -> DateTimeOffset {
        DateTimeOffset::utc(2026, 10, 25, 12, 0, 0).unwrap()
    }

    const KEY: &str = "label:carnivor records:H";

    fn seed(minutes: i64, origin: SeedOrigin) -> DiscoverEvent {
        DiscoverEvent {
            seed_key: Some(KEY.into()),
            kind: Some(SeedKind::Label),
            name: Some("Carnivor Records".into()),
            genre: Some("H".into()),
            origin: Some(origin),
            url: Some("https://carnivorrecords.bandcamp.com".into()),
            ..DiscoverEvent::new("seed-add", t0().add_minutes(minutes))
        }
    }

    fn mark(month: &str, minutes: i64, clear: bool) -> DiscoverEvent {
        DiscoverEvent {
            seed_key: Some(KEY.into()),
            month: Some(month.into()),
            clear: if clear { Some(true) } else { None },
            ..DiscoverEvent::new("watermark", t0().add_minutes(minutes))
        }
    }

    fn only_seed(s: &DiscoverState) -> &Seed {
        assert_eq!(s.seeds.len(), 1);
        &s.seeds[0]
    }

    #[test]
    fn watermarks_only_move_forward_unless_set_by_hand() {
        let s = DiscoverState::fold(&[
            seed(0, SeedOrigin::TopList),
            mark("2023-06", 1, false),
            mark("2022-01", 2, false),
            mark("2023-04", 3, false),
        ]);
        assert_eq!(only_seed(&s).watermark.as_deref(), Some("2023-06"));

        let s = DiscoverState::fold(&[
            seed(0, SeedOrigin::TopList),
            mark("2023-06", 1, false),
            mark("2021-05", 2, true),
        ]);
        assert_eq!(only_seed(&s).watermark.as_deref(), Some("2021-05"));
    }

    #[test]
    fn events_from_two_devices_merge_by_time_and_the_later_verdict_wins() {
        let tablet = DiscoverEvent {
            device: "tablet".into(),
            track_key: Some("bandcamp:1".into()),
            pass1: Some(Pass1::Like),
            rating: Some(4),
            ..DiscoverEvent::new("track", t0().add_minutes(5))
        };
        let laptop = DiscoverEvent {
            device: "laptop".into(),
            track_key: Some("bandcamp:1".into()),
            pass1: Some(Pass1::Skip),
            note: Some("too slow".into()),
            ..DiscoverEvent::new("track", t0().add_minutes(1))
        };

        let s = DiscoverState::fold(&[tablet, laptop]); // order of arrival does not matter

        let t = &s.tracks["bandcamp:1"];
        assert_eq!(t.pass1, Some(Pass1::Like));
        assert_eq!(t.rating, Some(4));
        assert_eq!(t.note.as_deref(), Some("too slow"));
        assert!(t.heard);
    }

    #[test]
    fn clearing_a_verdict_keeps_the_track_heard() {
        let s = DiscoverState::fold(&[
            DiscoverEvent {
                track_key: Some("bandcamp:1".into()),
                pass1: Some(Pass1::Like),
                decision: Some(Decision::Buy),
                rating: Some(5),
                ..DiscoverEvent::new("track", t0())
            },
            DiscoverEvent {
                track_key: Some("bandcamp:1".into()),
                clear: Some(true),
                ..DiscoverEvent::new("track", t0().add_minutes(1))
            },
        ]);
        let t = &s.tracks["bandcamp:1"];
        assert_eq!((t.pass1, t.decision, t.rating), (None, None, None));
        assert!(t.heard);
    }

    #[test]
    fn re_adding_a_seed_keeps_the_stronger_origin() {
        let s = DiscoverState::fold(&[seed(0, SeedOrigin::TopList), seed(1, SeedOrigin::EtiLisaa)]);
        assert_eq!(only_seed(&s).origin, SeedOrigin::EtiLisaa);
    }

    #[test]
    fn not_on_bandcamp_clears_the_url_and_setting_a_url_clears_the_mark() {
        let marked = DiscoverEvent {
            seed_key: Some(KEY.into()),
            not_on_bandcamp: Some(true),
            ..DiscoverEvent::new("seed-url", t0().add_minutes(1))
        };
        let s = DiscoverState::fold(&[seed(0, SeedOrigin::TopList), marked.clone()]);
        assert!(s.seeds[KEY].not_on_bandcamp);
        assert_eq!(s.seeds[KEY].bandcamp_url, None);

        let url = DiscoverEvent {
            seed_key: Some(KEY.into()),
            url: Some("https://carnivorrecords.bandcamp.com".into()),
            ..DiscoverEvent::new("seed-url", t0().add_minutes(2))
        };
        let s = DiscoverState::fold(&[seed(0, SeedOrigin::TopList), marked, url]);
        assert!(!s.seeds[KEY].not_on_bandcamp);
        assert_eq!(
            s.seeds[KEY].bandcamp_url.as_deref(),
            Some("https://carnivorrecords.bandcamp.com")
        );

        // Logs written before the mark existed read as "not marked".
        assert!(!DiscoverState::fold(&[seed(0, SeedOrigin::TopList)]).seeds[KEY].not_on_bandcamp);
    }

    #[test]
    fn jsonl_round_trip_skips_bad_lines() {
        let events = [seed(0, SeedOrigin::TopList), mark("2024-02", 1, false)];
        let text = serialize_log(&events) + "{not json\n";
        let back = parse_log(&text);
        assert_eq!(back.len(), 2);
        assert_eq!(
            only_seed(&DiscoverState::fold(&back)).watermark.as_deref(),
            Some("2024-02")
        );
        assert!(text.contains("\"t\":\"seed-add\""));
    }

    #[test]
    fn the_log_line_is_the_dotnet_shape() {
        let line = serialize_log(&[seed(0, SeedOrigin::TopList)]);
        assert_eq!(
            line,
            "{\"t\":\"seed-add\",\"at\":\"2026-10-25T12:00:00+00:00\",\"dev\":\"\",\"n\":0,\"seed\":\"label:carnivor records:H\",\
             \"kind\":\"Label\",\"name\":\"Carnivor Records\",\"genre\":\"H\",\"origin\":\"TopList\",\
             \"url\":\"https://carnivorrecords.bandcamp.com\"}\n"
        );
        // A line missing its type or time is a bad line.
        assert!(parse_log("{\"at\":\"2026-10-25T12:00:00+00:00\"}\n{\"t\":\"x\"}").is_empty());
        let dated = parse_log(
            "{\"t\":\"track\",\"at\":\"2026-10-25T12:00:00Z\",\"rdate\":\"2020-08-19\",\"pass1\":\"Maybe\"}",
        );
        assert_eq!(dated[0].release_date, NaiveDate::from_ymd_opt(2020, 8, 19));
        assert_eq!(dated[0].pass1, Some(Pass1::Maybe));
    }

    #[test]
    fn before_the_watermark() {
        for (date, watermark, before) in [
            ("2026-10-20", "2026-10-25", true),
            ("2026-10-25", "2026-10-25", true),
            ("2026-10-26", "2026-10-25", false), // later in October still appears with a day watermark
            ("2026-10-31", "2026-10", true),     // a month covers its last day (OneNote precision)
            ("2026-11-01", "2026-10", false),
        ] {
            assert_eq!(
                before_watermark(parse_iso_date(date), Some(watermark)),
                before,
                "{date} {watermark}"
            );
        }
        assert!(!before_watermark(None, Some("2026-10")));
        assert_eq!(
            last_day(Some("2024-02")),
            NaiveDate::from_ymd_opt(2024, 2, 29)
        );
        assert!(!is_watermark(Some("2024-2")) && !is_month(Some("2024-13")));
    }

    #[test]
    fn a_day_raises_a_month_only_when_it_is_later() {
        let at = DateTimeOffset::unix_epoch();
        let seed = DiscoverEvent {
            seed_key: Some("s".into()),
            kind: Some(SeedKind::Label),
            name: Some("L".into()),
            genre: Some("H".into()),
            ..DiscoverEvent::new("seed-add", at)
        };
        let mark = |m: &str, s: i64| DiscoverEvent {
            seed_key: Some("s".into()),
            month: Some(m.into()),
            ..DiscoverEvent::new("watermark", at.add_seconds(s))
        };

        let s = DiscoverState::fold(&[seed.clone(), mark("2026-10", 1), mark("2026-10-25", 2)]);
        assert_eq!(s.seeds["s"].watermark.as_deref(), Some("2026-10"));
        let s = DiscoverState::fold(&[seed, mark("2026-09", 1), mark("2026-10-25", 2)]);
        assert_eq!(s.seeds["s"].watermark.as_deref(), Some("2026-10-25"));
    }

    #[test]
    fn a_heard_release_from_beatport_hides_the_same_release_from_bandcamp() {
        let state = DiscoverState::fold(&[DiscoverEvent {
            release_url: Some("beatport:4930160".into()),
            release_title: Some("Toxic Compilation 2025 V.1".into()),
            artist: Some("Various Artists".into()),
            ..DiscoverEvent::new("release-heard", DateTimeOffset::unix_epoch())
        }]);
        assert!(state.is_release_heard(
            "https://toxic.bandcamp.com/album/toxic-compilation-2025-vol-1",
            Some("Toxic Compilation 2025 Vol. 1"),
            Some("Toxic"),
            Some("Various Artists")
        ));
        assert!(!state.is_release_heard(
            "https://toxic.bandcamp.com/album/other",
            Some("Toxic Compilation 2026"),
            Some("Toxic"),
            None
        ));
        assert!(state.is_release_heard("BEATPORT:4930160", None, None, None));
    }

    #[test]
    fn track_url_keys() {
        assert_eq!(
            track_url_key(" HTTP://X.bandcamp.com/track/a/?from=x#t "),
            "https://x.bandcamp.com/track/a"
        );
        assert_eq!(
            url_track_key("https://x.bandcamp.com/track/a"),
            "url:https://x.bandcamp.com/track/a"
        );
    }
}
