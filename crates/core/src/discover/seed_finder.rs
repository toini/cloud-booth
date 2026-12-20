//! `SeedFinder`: turns the collection into seed candidates (ADR 20261025-54 §3).
//! Pure: the same tracks and day always give the same list.

use std::collections::HashMap;

use chrono::NaiveDate;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use super::names;
use crate::text::{Re, cmp_ignore_case, is_null_or_white_space, round_half_even};
use crate::time::days_between;

/// A collection track as seed finding sees it. Built from the parsed NML by the app's Discover service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionTrack {
    pub artist: String,
    pub title: String,
    pub label: Option<String>,
    /// 0–5, from RANKING (51 per star).
    pub stars: i32,
    pub plays: i32,
    pub imported: Option<NaiveDate>,
    pub last_played: Option<NaiveDate>,
    pub comment: Option<String>,
    /// Genre folders whose playlists hold the track, most playlists first.
    pub genres: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SeedKind {
    Label,
    Artist,
}

/// Why a seed was proposed. Order is priority: "eti lisää" first (ADR decision 7).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub enum SeedOrigin {
    EtiLisaa,
    Playlist,
    TopList,
    #[default]
    Manual,
    Import,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SeedCandidate {
    pub kind: SeedKind,
    pub name: String,
    pub genre: String,
    pub origin: SeedOrigin,
    pub tracks: i32,
    pub rated4: i32,
    pub plays: i32,
    pub last_activity: Option<NaiveDate>,
    pub score: f64,
    pub reason: String,
}

impl SeedCandidate {
    #[must_use]
    pub fn key(&self) -> String {
        seed_key(self.kind, &self.name, &self.genre)
    }
}

/// "label:carnivor records:H".
#[must_use]
pub fn seed_key(kind: SeedKind, name: &str, genre: &str) -> String {
    let kind = match kind {
        SeedKind::Label => "label",
        SeedKind::Artist => "artist",
    };
    format!("{kind}:{}:{genre}", names::entity_key(Some(name)))
}

/// "eti lisää", "Etsi lisää", "ETI LISÄÄ", "eti lisaa". Not "lisää luuppi" ("add a loop").
static ETI_LISAA: Re = Re::new(r"(?i)\bets?i\s+lis(?:ää|aa|äa|aä)\b");

#[must_use]
pub fn says_eti_lisaa(comment: Option<&str>) -> bool {
    comment.is_some_and(|c| ETI_LISAA.get().is_match(c))
}

/// Every track whose comment asks to "search for more" seeds its artist(s) and
/// its label, in the genre whose playlists hold it most.
#[must_use]
pub fn eti_lisaa(collection: &[CollectionTrack]) -> Vec<SeedCandidate> {
    let mut result: IndexMap<String, SeedCandidate> = IndexMap::new();
    let mut add = |c: SeedCandidate| {
        result.entry(c.key()).or_insert(c);
    };
    for t in collection {
        let (Some(comment), Some(genre)) = (t.comment.as_deref(), t.genres.first()) else {
            continue;
        };
        if !says_eti_lisaa(Some(comment)) {
            continue;
        }
        let reason = format!("“{}” on {} – {}", comment.trim(), t.artist, t.title);
        let candidate = |kind, name: String| SeedCandidate {
            kind,
            name,
            genre: genre.clone(),
            origin: SeedOrigin::EtiLisaa,
            tracks: 1,
            rated4: i32::from(t.stars >= 4),
            plays: t.plays,
            last_activity: latest(t.imported, t.last_played),
            score: 1000.0,
            reason: reason.clone(),
        };

        for artist in names::split_artists(Some(&t.artist)) {
            add(candidate(SeedKind::Artist, artist));
        }
        if let Some(label) = t
            .label
            .as_deref()
            .filter(|l| !is_null_or_white_space(Some(l)) && !names::is_stop_name(Some(l)))
        {
            add(candidate(SeedKind::Label, label.trim().to_owned()));
        }
    }
    let mut seeds: Vec<SeedCandidate> = result.into_values().collect();
    seeds.sort_by(|a, b| {
        a.genre
            .cmp(&b.genre)
            .then(a.kind.cmp(&b.kind))
            .then_with(|| cmp_ignore_case(&a.name, &b.name))
    });
    seeds
}

/// Which credits of a playlist's tracks to seed from.
#[derive(Debug, Clone, Copy)]
pub struct PlaylistSeeds {
    pub min_stars: i32,
    pub artists: bool,
    pub labels: bool,
}

impl Default for PlaylistSeeds {
    fn default() -> Self {
        Self {
            min_stars: 4,
            artists: true,
            labels: true,
        }
    }
}

/// The artists and labels of a playlist's well-rated tracks (ADR §3.2): "take the
/// H16 tracklist, find the tracks with a good rating and use the artist or label
/// for searching". Each track counts once, however often the playlist holds it.
#[must_use]
pub fn from_playlist(
    playlist_tracks: &[CollectionTrack],
    genre: &str,
    playlist_name: &str,
    options: PlaylistSeeds,
) -> Vec<SeedCandidate> {
    let mut distinct: Vec<&CollectionTrack> = Vec::new();
    for t in playlist_tracks {
        if !distinct.contains(&t) {
            distinct.push(t);
        }
    }
    let picked: Vec<&CollectionTrack> = distinct
        .into_iter()
        .filter(|t| t.stars >= options.min_stars)
        .collect();
    let reason = format!(
        "{playlist_name}, tracks rated {}★ or more",
        options.min_stars
    );
    let mut seeds = tally(
        &picked,
        genre,
        SeedOrigin::Playlist,
        options.artists,
        options.labels,
        &reason,
        None,
    );
    seeds.sort_by(|a, b| {
        b.tracks
            .cmp(&a.tracks)
            .then(a.kind.cmp(&b.kind))
            .then_with(|| cmp_ignore_case(&a.name, &b.name))
    });
    seeds
}

/// Per-genre top lists (ADR §3.1, §3.3): an artist or label is a candidate in a
/// genre when it has ≥ 2 tracks, or ≥ 1 track rated ≥ 4★, in that genre's
/// playlists. Ranked by 3 × rated-4★ + plays / 20 + recency.
#[must_use]
pub fn top_list(
    collection: &[CollectionTrack],
    genre: &str,
    kind: SeedKind,
    today: NaiveDate,
    take: usize,
) -> Vec<SeedCandidate> {
    let in_genre: Vec<&CollectionTrack> = collection
        .iter()
        .filter(|t| t.genres.iter().any(|g| g == genre))
        .collect();
    let mut seeds: Vec<SeedCandidate> = tally(
        &in_genre,
        genre,
        SeedOrigin::TopList,
        kind == SeedKind::Artist,
        kind == SeedKind::Label,
        "",
        Some(today),
    )
    .into_iter()
    .filter(|c| c.tracks >= 2 || c.rated4 >= 1)
    .collect();
    seeds.sort_by(|a, b| {
        crate::text::cmp_f64(b.score, a.score)
            .then(b.tracks.cmp(&a.tracks))
            .then_with(|| cmp_ignore_case(&a.name, &b.name))
    });
    seeds.truncate(take);
    seeds
}

/// How recent a last activity is, 0..5: 5 within a year, falling to 0 at five years.
#[must_use]
pub fn recency(last: Option<NaiveDate>, today: NaiveDate) -> f64 {
    let Some(last) = last else { return 0.0 };
    let days = days_between(last, today);
    if days <= 365 {
        return 5.0;
    }
    if days >= 5 * 365 {
        return 0.0;
    }
    #[allow(clippy::cast_precision_loss)] // under 5 × 365
    let days = days as f64;
    5.0 * (5.0 * 365.0 - days) / (4.0 * 365.0)
}

struct Tally {
    kind: SeedKind,
    spellings: HashMap<String, i32>,
    tracks: i32,
    rated4: i32,
    plays: i32,
    last: Option<NaiveDate>,
}

fn tally(
    tracks: &[&CollectionTrack],
    genre: &str,
    origin: SeedOrigin,
    artists: bool,
    labels: bool,
    reason: &str,
    today: Option<NaiveDate>,
) -> Vec<SeedCandidate> {
    let mut acc: IndexMap<String, Tally> = IndexMap::new();
    let mut count = |kind: SeedKind, name: &str, t: &CollectionTrack| {
        let v = acc
            .entry(seed_key(kind, name, genre))
            .or_insert_with(|| Tally {
                kind,
                spellings: HashMap::new(),
                tracks: 0,
                rated4: 0,
                plays: 0,
                last: None,
            });
        *v.spellings.entry(name.to_owned()).or_insert(0) += 1;
        v.tracks += 1;
        if t.stars >= 4 {
            v.rated4 += 1;
        }
        v.plays += t.plays;
        v.last = latest(v.last, latest(t.imported, t.last_played));
    };

    for t in tracks {
        if artists {
            for a in names::split_artists(Some(&t.artist)) {
                count(SeedKind::Artist, &a, t);
            }
        }
        if labels
            && let Some(label) = t
                .label
                .as_deref()
                .filter(|l| !is_null_or_white_space(Some(l)) && !names::is_stop_name(Some(l)))
        {
            count(SeedKind::Label, label.trim(), t);
        }
    }

    acc.into_values()
        .map(|v| {
            let name = v
                .spellings
                .iter()
                .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
                .map(|(n, _)| n.clone())
                .unwrap_or_default();
            let score = 3.0 * f64::from(v.rated4)
                + f64::from(v.plays) / 20.0
                + today.map_or(0.0, |d| recency(v.last, d));
            let why = if reason.is_empty() {
                format!(
                    "{} track{}, {} rated 4★+, {} plays",
                    v.tracks,
                    if v.tracks == 1 { "" } else { "s" },
                    v.rated4,
                    v.plays
                )
            } else {
                reason.to_owned()
            };
            SeedCandidate {
                kind: v.kind,
                name,
                genre: genre.to_owned(),
                origin,
                tracks: v.tracks,
                rated4: v.rated4,
                plays: v.plays,
                last_activity: v.last,
                score: round_half_even(score, 2),
                reason: why,
            }
        })
        .collect()
}

fn latest(a: Option<NaiveDate>, b: Option<NaiveDate>) -> Option<NaiveDate> {
    match (a, b) {
        (None, b) => b,
        (a, None) => a,
        (Some(a), Some(b)) => Some(a.max(b)),
    }
}

#[cfg(test)]
mod tests {
    //! SeedFinderTests from tests/server-unit/DiscoverLogicTests.cs.
    use super::*;
    use crate::models::track_date;

    fn t(
        artist: &str,
        title: &str,
        label: Option<&str>,
        stars: i32,
        genre: &str,
    ) -> CollectionTrack {
        CollectionTrack {
            artist: artist.into(),
            title: title.into(),
            label: label.map(Into::into),
            stars,
            plays: 0,
            imported: track_date::parse(Some("2025/12/13")),
            last_played: None,
            comment: None,
            genres: vec![genre.into()],
        }
    }

    #[test]
    fn eti_lisaa_marker() {
        for (comment, expected) in [
            (Some("KOVA LOPPU. eti lisaa"), true),
            (Some("3-1 Hullu. Eti lisää"), true),
            (Some("2-2 ETI LISÄÄ. pois 4. looppaa 4 kerran"), true),
            (Some("etsi lisää tältä labelilta"), true),
            (Some("1-3 lisää luuppi!"), false),
            (Some("leikattu"), false),
            (None, false),
        ] {
            assert_eq!(says_eti_lisaa(comment), expected, "{comment:?}");
        }
    }

    #[test]
    fn eti_lisaa_seeds_the_artist_and_the_label_in_the_tracks_genre() {
        let tracks = [
            CollectionTrack {
                comment: Some("KOVA LOPPU. eti lisaa".into()),
                ..t(
                    "Obwigszyh",
                    "1616 (Original Mix)",
                    Some("Carnivor Records"),
                    5,
                    "H",
                )
            },
            CollectionTrack {
                comment: Some("1-3 lisää luuppi!".into()),
                ..t("Dragon", "Tetrakis", Some("2TO6 Records"), 5, "P")
            },
            t("Someone", "Else", Some("Other"), 5, "H"),
        ];

        let seeds = eti_lisaa(&tracks);

        assert_eq!(seeds.len(), 2);
        assert!(seeds.iter().any(|s| s.kind == SeedKind::Artist
            && s.name == "Obwigszyh"
            && s.genre == "H"
            && s.origin == SeedOrigin::EtiLisaa));
        assert!(
            seeds.iter().any(|s| s.kind == SeedKind::Label
                && s.name == "Carnivor Records"
                && s.genre == "H")
        );
        assert!(seeds.iter().all(|s| s.reason.contains("eti lisaa")));
        // Labels sort before artists within a genre.
        assert_eq!(seeds[0].kind, SeedKind::Label);
    }

    #[test]
    fn playlist_seed_counts_well_rated_tracks_once_each() {
        let a = t("Hefty", "One", Some("Darker Sounds"), 5, "H");
        let b = t("Hefty", "Two", Some("Darker Sounds"), 4, "H");
        let c = t("Noseda", "Three", Some("Erebos Records"), 4, "H");
        let d = t("Various Artists", "Four", Some("RAW."), 4, "H");
        let low = t("Low", "Five", Some("Fresh Cut"), 3, "H");
        let playlist = [a.clone(), b, c, d, low, a]; // a appears twice, like H16's duplicates

        let seeds = from_playlist(
            &playlist,
            "H",
            "H16 2023/2025 Darker Sounds-2",
            PlaylistSeeds::default(),
        );

        // Most tracks first, labels before artists, then by name.
        let names: Vec<_> = seeds.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            ["Darker Sounds", "Hefty", "Erebos Records", "RAW.", "Noseda"]
        );
        assert_eq!(
            seeds.iter().find(|s| s.name == "Hefty").map(|s| s.tracks),
            Some(2)
        );
        assert!(
            !seeds
                .iter()
                .any(|s| ["Various Artists", "Low", "Fresh Cut"].contains(&s.name.as_str()))
        );
        assert!(seeds.iter().all(|s| s.origin == SeedOrigin::Playlist));

        let labels_only = from_playlist(
            &playlist,
            "H",
            "x",
            PlaylistSeeds {
                min_stars: 3,
                artists: false,
                labels: true,
            },
        );
        let mut names: Vec<_> = labels_only.iter().map(|s| s.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            ["Darker Sounds", "Erebos Records", "Fresh Cut", "RAW."]
        );
    }

    #[test]
    fn top_list_needs_two_tracks_or_one_good_one_and_ranks_recent_rated_plays() {
        let today = NaiveDate::from_ymd_opt(2026, 10, 25).unwrap();
        let with = |artist: &str,
                    title: &str,
                    label: &str,
                    stars: i32,
                    genre: &str,
                    plays: i32,
                    imported: &str| CollectionTrack {
            plays,
            imported: track_date::parse(Some(imported)),
            ..t(artist, title, Some(label), stars, genre)
        };
        let tracks = [
            with(
                "A",
                "1",
                "Industrial Philharmonics",
                3,
                "H",
                100,
                "2017/1/1",
            ),
            with(
                "B",
                "2",
                "Industrial Philharmonics",
                3,
                "H",
                100,
                "2017/1/1",
            ),
            with("C", "3", "Darker Sounds", 5, "H", 10, "2025/12/13"),
            with("D", "4", "One Off", 2, "H", 0, "2025/12/13"),
            with("E", "5", "Psy Label", 5, "P", 0, "2025/12/13"),
        ];

        let labels = top_list(&tracks, "H", SeedKind::Label, today, 30);

        let names: Vec<_> = labels.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["Industrial Philharmonics", "Darker Sounds"]);
        assert!((labels[0].score - 10.0).abs() < 1e-12); // 200 plays / 20, no 4★, 9 years old
        assert!((labels[1].score - (3.0 + 0.5 + 5.0)).abs() < 1e-12); // one 4★, 10 plays, imported within the year
    }

    #[test]
    fn recency() {
        let today = NaiveDate::from_ymd_opt(2026, 10, 25).unwrap();
        for (last, expected) in [
            (Some("2026-01-01"), 5.0),
            (Some("2021-10-25"), 0.0),
            (None, 0.0),
        ] {
            let last = last.and_then(crate::time::parse_iso_date);
            assert!((super::recency(last, today) - expected).abs() < 0.005);
        }
        let three_years = NaiveDate::from_ymd_opt(2023, 10, 26).unwrap();
        assert!(
            (super::recency(Some(three_years), today) - 5.0 * (5.0 * 365.0 - 1095.0) / 1460.0)
                .abs()
                < 1e-9
        );
    }

    #[test]
    fn the_most_used_spelling_names_the_seed() {
        let tracks = [
            t("HEFTY", "1", None, 5, "H"),
            t("Hefty", "2", None, 5, "H"),
            t("Hefty", "3", None, 5, "H"),
        ];
        let seeds = from_playlist(&tracks, "H", "x", PlaylistSeeds::default());
        assert_eq!(seeds.len(), 1);
        assert_eq!(seeds[0].name, "Hefty");
        assert_eq!(seeds[0].key(), "artist:hefty:H");
    }
}
