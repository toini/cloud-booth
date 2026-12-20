//! `Queue.cs`: store releases as the client keeps them, the owned-track index,
//! and the Listen queue (ADR 20261025-54 §4, §5.2). Also the shortlist's
//! copy-links text (`DiscoverService.ShortlistText`).

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::NaiveDate;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use super::names;
use super::state::{DiscoverState, Seed, TrackState, before_watermark, last_day, track_url_key};
use crate::text::{cmp_ignore_case, is_null_or_white_space, upper_invariant};
use crate::time::format_iso_date;

/// A track of a store release. Cached in `localStorage` as camelCase JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseTrack {
    pub track_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<i32>,
    pub title: String,
    pub artist: String,
    pub duration: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_url: Option<String>,
    pub playable: bool,
}

/// A store release, with the seed that found it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseInfo {
    pub source: String,
    pub url: String,
    pub title: String,
    pub artist: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<NaiveDate>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub tracks: Vec<ReleaseTrack>,
    pub seed_key: String,
}

/// "bandcamp:1402866115".
#[must_use]
pub fn track_key(source: &str, track_id: i64) -> String {
    format!("{source}:{track_id}")
}

#[derive(Debug, Clone, PartialEq)]
pub struct QueueItem {
    pub track_key: String,
    pub release: ReleaseInfo,
    pub track: ReleaseTrack,
}

/// Tracks Toni already owns (ADR §6.2): never queued. Matching is by normalised
/// title ("(Original Mix)" and featured artists dropped, other mix names kept)
/// plus at least one shared artist.
#[derive(Debug, Clone, Default)]
pub struct OwnedIndex {
    by_title: HashMap<String, Vec<BTreeSet<String>>>,
}

impl OwnedIndex {
    pub fn new<'a>(collection: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut by_title: HashMap<String, Vec<BTreeSet<String>>> = HashMap::new();
        for (artist, title) in collection {
            let key = names::title_key(Some(title));
            if key.is_empty() {
                continue;
            }
            by_title
                .entry(key)
                .or_default()
                .push(names::artist_keys(Some(artist)));
        }
        Self { by_title }
    }

    #[must_use]
    pub fn count(&self) -> usize {
        self.by_title.values().map(Vec::len).sum()
    }

    #[must_use]
    pub fn owns(&self, artist: &str, title: &str) -> bool {
        let Some(candidates) = self.by_title.get(&names::title_key(Some(title))) else {
            return false;
        };
        let artists = names::artist_keys(Some(artist));
        candidates.iter().any(|c| !c.is_disjoint(&artists))
    }
}

/// The Listen queue for one genre: every track of a fetched release that Toni
/// has not heard, does not own, and that is newer than its seed's watermark;
/// oldest release first, then track order.
#[must_use]
pub fn build(
    state: &DiscoverState,
    genre: &str,
    releases: &[ReleaseInfo],
    owned: &OwnedIndex,
) -> Vec<QueueItem> {
    let mut items = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let heard_urls = state.heard_track_urls();

    // GroupBy URL (ignoring case), first of each, in first-seen order.
    let mut by_url: IndexMap<String, &ReleaseInfo> = IndexMap::new();
    for r in releases.iter().filter(|r| {
        state
            .seeds
            .get(&r.seed_key)
            .is_some_and(|s| s.genre == genre)
    }) {
        by_url.entry(upper_invariant(&r.url)).or_insert(r);
    }
    let mut ordered: Vec<&ReleaseInfo> = by_url.into_values().collect();
    ordered.sort_by(|a, b| {
        a.date
            .is_none()
            .cmp(&b.date.is_none())
            .then(a.date.cmp(&b.date))
            .then_with(|| cmp_ignore_case(&a.title, &b.title))
    });

    for release in ordered {
        if state.is_release_heard(
            &release.url,
            Some(&release.title),
            release.label.as_deref(),
            Some(&release.artist),
        ) {
            continue;
        }
        let Some(seed) = state.seeds.get(&release.seed_key) else {
            continue;
        };
        if before_watermark(release.date, seed.watermark.as_deref()) {
            continue;
        }

        let mut tracks: Vec<&ReleaseTrack> = release.tracks.iter().collect();
        tracks.sort_by_key(|t| t.number.unwrap_or(i32::MAX));
        for track in tracks {
            let key = track_key(&release.source, track.track_id);
            if !seen.insert(key.clone()) {
                continue;
            }
            if state.tracks.contains_key(&key) {
                continue; // heard, whatever the verdict
            }
            if track
                .track_url
                .as_deref()
                .is_some_and(|u| heard_urls.contains(&track_url_key(u)))
            {
                continue; // heard, known by URL
            }
            if owned.owns(&track.artist, &track.title) {
                continue; // already in the collection
            }
            items.push(QueueItem {
                track_key: key,
                release: release.clone(),
                track: track.clone(),
            });
        }
    }
    items
}

/// The month a seed can be marked "heard through": the newest month whose
/// releases, and all older ones, have no unheard track left. `None` when nothing advances.
#[must_use]
pub fn heard_through(
    state: &DiscoverState,
    seed: &Seed,
    releases: &[ReleaseInfo],
    owned: &OwnedIndex,
) -> Option<String> {
    let heard_urls = state.heard_track_urls();
    let mut months: IndexMap<String, Vec<&ReleaseInfo>> = IndexMap::new();
    for r in releases.iter().filter(|r| r.seed_key == seed.key) {
        if let Some(d) = r.date {
            months
                .entry(d.format("%Y-%m").to_string())
                .or_default()
                .push(r);
        }
    }
    months.sort_keys();

    let mut through: Option<String> = None;
    for (month, list) in &months {
        let done = list.iter().all(|release| {
            state.is_release_heard(
                &release.url,
                Some(&release.title),
                release.label.as_deref(),
                Some(&release.artist),
            ) || before_watermark(release.date, seed.watermark.as_deref())
                || release.tracks.iter().all(|t| {
                    state
                        .tracks
                        .contains_key(&track_key(&release.source, t.track_id))
                        || t.track_url
                            .as_deref()
                            .is_some_and(|u| heard_urls.contains(&track_url_key(u)))
                        || owned.owns(&t.artist, &t.title)
                })
        });
        if !done {
            break;
        }
        through = Some(month.clone());
    }
    let through = through?;
    let advances = match last_day(seed.watermark.as_deref()) {
        None => true,
        Some(current) => last_day(Some(&through)).is_some_and(|t| t > current),
    };
    advances.then_some(through)
}

/// The shortlist as text for the clipboard: grouped by release, its URL first.
#[must_use]
pub fn shortlist_text(tracks: &[TrackState]) -> String {
    let mut groups: IndexMap<&str, Vec<&TrackState>> = IndexMap::new();
    for t in tracks {
        groups
            .entry(t.release_url.as_deref().unwrap_or(""))
            .or_default()
            .push(t);
    }
    let mut out = String::new();
    for (url, release) in groups {
        let first = release[0];
        if let Some(label) = &first.label {
            out.push_str(label);
            out.push_str(" — ");
        }
        out.push_str(first.release_title.as_deref().unwrap_or(""));
        if let Some(d) = first.release_date {
            out.push_str(&format!(" ({})", format_iso_date(d)));
        }
        out.push('\n');
        if !url.is_empty() {
            out.push_str(url);
            out.push('\n');
        }
        for t in release {
            out.push_str("  ");
            out.push_str(t.artist.as_deref().unwrap_or(""));
            out.push_str(" – ");
            out.push_str(t.title.as_deref().unwrap_or(""));
            if let Some(r) = t.rating {
                out.push(' ');
                out.push_str(&"★".repeat(usize::try_from(r).unwrap_or(0)));
            }
            if let Some(note) = t
                .note
                .as_deref()
                .filter(|n| !is_null_or_white_space(Some(n)))
            {
                out.push_str(" — ");
                out.push_str(note);
            }
            out.push('\n');
        }
        out.push('\n');
    }
    format!("{}\n", out.trim_end())
}

#[cfg(test)]
mod tests {
    //! QueueBuilderTests and ShortlistTests (DiscoverLogicTests.cs).
    use super::*;
    use crate::discover::seed_finder::SeedKind;
    use crate::discover::state::{DiscoverEvent, Pass1};
    use crate::time::{DateTimeOffset, parse_iso_date};

    const SEED_KEY: &str = "label:carnivor records:H";

    fn state(watermark: Option<&str>) -> DiscoverState {
        let mut events = vec![DiscoverEvent {
            seed_key: Some(SEED_KEY.into()),
            kind: Some(SeedKind::Label),
            name: Some("Carnivor Records".into()),
            genre: Some("H".into()),
            ..DiscoverEvent::new("seed-add", DateTimeOffset::unix_epoch())
        }];
        if let Some(w) = watermark {
            events.push(DiscoverEvent {
                seed_key: Some(SEED_KEY.into()),
                month: Some(w.into()),
                ..DiscoverEvent::new("watermark", DateTimeOffset::unix_epoch().add_seconds(1))
            });
        }
        DiscoverState::fold(&events)
    }

    fn release(slug: &str, date: &str, tracks: &[(i64, &str, &str)]) -> ReleaseInfo {
        ReleaseInfo {
            source: "bandcamp".into(),
            url: format!("https://carnivorrecords.bandcamp.com/album/{slug}"),
            title: slug.into(),
            artist: "Various".into(),
            label: Some("Carnivor Records".into()),
            date: parse_iso_date(date),
            tags: vec![],
            tracks: (1..)
                .zip(tracks)
                .map(|(n, (id, artist, title))| ReleaseTrack {
                    track_id: *id,
                    number: Some(n),
                    title: (*title).into(),
                    artist: (*artist).into(),
                    duration: 300.0,
                    track_url: None,
                    playable: true,
                })
                .collect(),
            seed_key: SEED_KEY.into(),
        }
    }

    fn internal_motion() -> ReleaseInfo {
        release(
            "internal-motion",
            "2020-08-19",
            &[
                (1_402_866_115, "obwigszyh", "1616 (Original Mix)"),
                (776_289_323, "obwigszyh", "Internal Motion (Original Mix)"),
            ],
        )
    }
    fn newer() -> ReleaseInfo {
        release("newer", "2024-03-01", &[(1, "X", "A"), (2, "X", "B")])
    }
    fn older() -> ReleaseInfo {
        release("older", "2019-05-01", &[(3, "Y", "C")])
    }
    fn owned() -> OwnedIndex {
        OwnedIndex::new([("Obwigszyh", "1616 (Original Mix)")])
    }
    fn keys(q: &[QueueItem]) -> Vec<&str> {
        q.iter().map(|i| i.track_key.as_str()).collect()
    }
    fn track_event(key: &str) -> DiscoverEvent {
        DiscoverEvent {
            track_key: Some(key.into()),
            ..DiscoverEvent::new("track", DateTimeOffset::unix_epoch())
        }
    }

    #[test]
    fn oldest_release_first_owned_tracks_never_appear() {
        let q = build(
            &state(None),
            "H",
            &[newer(), internal_motion(), older()],
            &owned(),
        );
        assert_eq!(
            keys(&q),
            [
                "bandcamp:3",
                "bandcamp:776289323",
                "bandcamp:1",
                "bandcamp:2"
            ]
        );
    }

    #[test]
    fn releases_on_or_before_the_watermark_are_never_queued() {
        let q = build(
            &state(Some("2020-08")),
            "H",
            &[newer(), internal_motion(), older()],
            &owned(),
        );
        assert_eq!(keys(&q), ["bandcamp:1", "bandcamp:2"]);
    }

    #[test]
    fn heard_tracks_and_heard_releases_never_come_back_whatever_the_verdict() {
        let mut s = state(None);
        s.apply(&DiscoverEvent {
            pass1: Some(Pass1::Like),
            ..track_event("bandcamp:1")
        });
        s.apply(&DiscoverEvent {
            clear: Some(true),
            ..track_event("bandcamp:2")
        });
        s.apply(&DiscoverEvent {
            release_url: Some(older().url),
            ..DiscoverEvent::new("release-heard", DateTimeOffset::unix_epoch())
        });

        let q = build(&s, "H", &[newer(), internal_motion(), older()], &owned());

        assert_eq!(keys(&q), ["bandcamp:776289323"]);
    }

    #[test]
    fn other_genres_seeds_stay_out() {
        assert!(build(&state(None), "Z", &[newer()], &owned()).is_empty());
    }

    #[test]
    fn heard_through_is_offered_up_to_the_first_month_with_something_left() {
        let mut s = state(None);
        let seed = s.seeds[SEED_KEY].clone();
        s.apply(&DiscoverEvent {
            pass1: Some(Pass1::Skip),
            ..track_event("bandcamp:3")
        });
        s.apply(&DiscoverEvent {
            pass1: Some(Pass1::Like),
            ..track_event("bandcamp:776289323")
        });

        // 2019-05 heard, 2020-08 heard (one track owned), 2024-03 untouched.
        assert_eq!(
            heard_through(&s, &seed, &[newer(), internal_motion(), older()], &owned()).as_deref(),
            Some("2020-08")
        );
        let marked = Seed {
            watermark: Some("2021-01".into()),
            ..seed
        };
        assert_eq!(
            heard_through(
                &s,
                &marked,
                &[newer(), internal_motion(), older()],
                &owned()
            ),
            None
        );
    }

    #[test]
    fn copy_links_groups_by_release_with_its_url_first() {
        let base = TrackState {
            release_url: Some("https://carnivorrecords.bandcamp.com/album/internal-motion".into()),
            label: Some("Carnivor Records".into()),
            release_title: Some("Internal Motion".into()),
            release_date: NaiveDate::from_ymd_opt(2020, 8, 19),
            artist: Some("obwigszyh".into()),
            ..TrackState::new("bandcamp:1")
        };
        let tracks = [
            TrackState {
                title: Some("Burnt Side (Original Mix)".into()),
                rating: Some(4),
                note: Some("kova loppu".into()),
                ..base.clone()
            },
            TrackState {
                key: "bandcamp:2".into(),
                title: Some("Track 4 (Original Mix)".into()),
                ..base
            },
        ];

        assert_eq!(
            shortlist_text(&tracks),
            "Carnivor Records — Internal Motion (2020-08-19)\n\
             https://carnivorrecords.bandcamp.com/album/internal-motion\n  \
             obwigszyh – Burnt Side (Original Mix) ★★★★ — kova loppu\n  \
             obwigszyh – Track 4 (Original Mix)\n"
        );
    }

    #[test]
    fn owned_index_counts_and_needs_a_shared_artist() {
        let idx = OwnedIndex::new([
            ("Obwigszyh", "1616 (Original Mix)"),
            ("A & B", "1616"),
            ("", ""),
        ]);
        assert_eq!(idx.count(), 2);
        assert!(idx.owns("obwigszyh", "1616"));
        assert!(idx.owns("B", "1616 (Original Mix)"));
        assert!(!idx.owns("Someone", "1616"));
    }

    #[test]
    fn release_cache_json_is_camel_case() {
        let json = serde_json::to_string(&older()).unwrap();
        assert!(json.starts_with(r#"{"source":"bandcamp","url":"https://carnivorrecords.bandcamp.com/album/older","title":"older""#));
        assert!(
            json.contains(r#""date":"2019-05-01""#)
                && json.contains(r#""seedKey":"label:carnivor records:H""#)
        );
        // .NET writes a whole double as 300, serde_json as 300.0; both read back the same.
        assert!(
            json.contains(r#"{"trackId":3,"number":1,"title":"C","artist":"Y","duration":300"#)
        );
        assert!(json.ends_with(r#""playable":true}],"seedKey":"label:carnivor records:H"}"#));
        let back: ReleaseInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(back, older());
    }
}
