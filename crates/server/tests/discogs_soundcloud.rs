//! The Discogs and SoundCloud adapters on recorded answers (`DiscogsTests.cs`, ADR 20261025-54
//! "Crates"): no test calls Discogs or SoundCloud.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashSet;

use common::*;
use server::clock::ManualClock;
use server::discover::discogs::{
    self, DiscogsSource, SearchResult, bandcamp_pages, first_artist, is_ambiguous, names,
    parse_profile, parse_release, parse_search, rank,
};
use server::discover::soundcloud::{guesses, parse_oembed, track_page};

// --- DiscogsParserTests ---

#[test]
fn search_results_split_the_artist_from_the_release_title() {
    let results = parse_search(&fixture("discogs", "search-tengri-patch-hell.json")).unwrap();
    let first = &results[0];
    assert_eq!(first.id, 29_681_248);
    assert_eq!(first.artist, "Tengri");
    assert_eq!(first.title, "Testimony 20");
    assert_eq!(first.year.as_deref(), Some("2024"));
    assert_eq!(first.labels, ["Parvati Records"]);
    assert!(first.formats.iter().any(|f| f == "File"));
    assert!(
        parse_search(&fixture("discogs", "search-empty.json"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_release_gives_its_tracklist_labels_and_date() {
    let release = parse_release(&fixture("discogs", "release-29681248-testimony-20.json"))
        .unwrap()
        .unwrap();
    assert_eq!(release.title, "Testimony 20");
    assert_eq!(release.released.as_deref(), Some("2024-02-02"));
    assert_eq!(release.labels.len(), 1);
    assert_eq!(release.labels[0].id, 10916);
    assert!(release.tracklist.iter().any(|t| t.title == "Patch Hell"));
    assert_eq!(
        release.uri.as_deref(),
        Some("https://www.discogs.com/release/29681248-Tengri-Testimony-20")
    );
}

#[test]
fn a_label_profile_gives_its_bandcamp_page_canonically() {
    let label = parse_profile(&fixture("discogs", "label-10916-parvati.json"))
        .unwrap()
        .unwrap();
    assert_eq!(label.name, "Parvati Records");
    assert_eq!(
        bandcamp_pages(label.urls.iter().map(String::as_str)),
        ["https://beatspace-parvati.bandcamp.com/music"]
    );
}

#[test]
fn artist_keys_drop_discogs_numbering_and_split_credits() {
    for (credit, keys) in [
        ("Purist (3) & Piazer*", vec!["purist", "piazer"]),
        ("Raveen ft. Mafia", vec!["raveen", "mafia"]),
        (
            "Critter & Xolotl & Gadikt",
            vec!["critter", "xolotl", "gadikt"],
        ),
    ] {
        let expected: HashSet<String> = keys.into_iter().map(str::to_owned).collect();
        assert_eq!(names::artist_keys(Some(credit)), expected, "{credit}");
    }
}

#[test]
fn the_search_uses_the_first_artist() {
    assert_eq!(
        first_artist("The Hierophants (Via Axis, Purist & Yachay)"),
        "The Hierophants"
    );
    assert_eq!(first_artist("Raveen ft. Mafia"), "Raveen");
    assert_eq!(first_artist("Tengri & Jahbo"), "Tengri");
}

#[test]
fn truncated_titles_match_the_start_and_search_without_the_mark() {
    assert_eq!(names::search_title(Some("Self R… (truncated)")), "Self R");
    assert!(names::title_matches(
        Some("Self R… (truncated)"),
        Some("Self Reflection"),
        true
    ));
    assert!(!names::title_matches(
        Some("Self R… (truncated)"),
        Some("Self Reflection"),
        false
    ));
    assert!(names::title_matches(
        Some("Wagwan (Original Mix)"),
        Some("Wagwan"),
        false
    ));
}

// --- DiscogsRankingTests ---

fn r(id: i64, artist: &str, title: &str, year: &str) -> SearchResult {
    SearchResult {
        id,
        artist: artist.into(),
        title: title.into(),
        year: Some(year.into()),
        labels: vec!["L".into()],
        catno: None,
        formats: vec!["File".into()],
        uri: Some(format!("/release/{id}")),
    }
}

#[test]
fn every_artist_credited_beats_a_compilation_and_a_stranger_is_dropped() {
    let ranked = rank(
        &[
            r(1, "Various", "Forest Sounds Vol. 2", "2024"),
            r(2, "Tengri & Jahbo", "Patch Hell", "2024"),
            r(3, "Someone Else", "Patch Hell", "2024"),
            r(4, "Tengri", "Testimony 20", "2024"),
        ],
        "Tengri & Jahbo",
        "Patch Hell",
    );
    assert_eq!(ranked.iter().map(|c| c.id).collect::<Vec<_>>(), [2, 4, 1]);
    assert_eq!(ranked[0].score, 6); // all artists 4, single named after the track 1, digital 1
    assert_eq!(
        ranked[0].web_url.as_deref(),
        Some("https://www.discogs.com/release/2")
    );
    assert!(!is_ambiguous(&ranked));
}

#[test]
fn the_recorded_search_ranks_the_album_with_the_track() {
    let results = parse_search(&fixture("discogs", "search-purist-clustered-souls.json")).unwrap();
    let ranked = rank(&results, "Purist & Piazer", "Clustered Souls");
    assert_eq!(ranked[0].artist, "Purist (3)");
    assert_eq!(ranked[0].title, "Paradox Manipulation");
}

#[test]
fn two_artists_sharing_a_name_are_ambiguous_but_an_ep_and_a_compilation_are_not() {
    let same_name = rank(
        &[
            r(1, "Nobot", "The Future EP", "2024"),
            r(2, "Nobot (2)", "Futures", "2024"),
        ],
        "Nobot",
        "The Future",
    );
    assert!(is_ambiguous(&same_name));

    let ep_and_va = rank(
        &[
            r(1, "Gidra", "Enter The Grid", "2024"),
            r(2, "Various", "Grid Comp", "2025"),
        ],
        "Gidra",
        "Enter The Grid",
    );
    assert!(!is_ambiguous(&ep_and_va));

    let same_artist = rank(
        &[r(1, "Tengri", "A", "2024"), r(2, "Tengri", "B", "2024")],
        "Tengri",
        "X",
    );
    assert!(!is_ambiguous(&same_artist));

    // A collaboration found on each artist's own album: both fine, nothing to ask.
    let each_artist = rank(
        &[r(1, "Tengri", "A", "2024"), r(2, "Jahbo", "B", "2024")],
        "Tengri & Jahbo",
        "X",
    );
    assert!(!is_ambiguous(&each_artist));
}

// --- DiscogsSourceTests ---

fn source() -> (DiscogsSource, std::sync::Arc<Recorded>) {
    let pages = [
        (
            discogs::search_url("Tengri", "Patch Hell"),
            fixture("discogs", "search-tengri-patch-hell.json"),
        ),
        (
            discogs::release_url(29_681_248),
            fixture("discogs", "release-29681248-testimony-20.json"),
        ),
        (
            discogs::label_url(10916),
            fixture("discogs", "label-10916-parvati.json"),
        ),
        (
            discogs::search_url("Ianuaria", "Bioport"),
            fixture("discogs", "search-empty.json"),
        ),
    ];
    let store = Recorded::new(&pages);
    let clock = ManualClock::new(chrono::Utc::now());
    let (fetcher, _) = polite(store.clone(), clock.clone(), 0.0, 1000);
    (
        DiscogsSource::new(fetcher.with_accept("application/json"), clock),
        store,
    )
}

#[tokio::test]
async fn a_lookup_reads_search_release_and_label_and_finds_the_bandcamp_page() {
    let (discogs, log) = source();
    let lookup = discogs
        .lookup("Tengri & Jahbo", "Patch Hell", None)
        .await
        .unwrap();
    let best = lookup.best.unwrap();
    assert_eq!(best.title, "Testimony 20");
    assert!(best.track_found);
    assert_eq!(best.labels, ["Parvati Records"]);
    assert_eq!(best.released.as_deref(), Some("2024-02-02"));
    assert_eq!(
        best.bandcamp_urls,
        ["https://beatspace-parvati.bandcamp.com/music"]
    );
    assert_eq!(log.count(), 3); // search, release, label: the label had a Bandcamp page, so no artist profile

    // Cached: the same lookup costs nothing.
    discogs
        .lookup("Tengri & Jahbo", "Patch Hell", None)
        .await
        .unwrap();
    assert_eq!(log.count(), 3);
    assert!(
        log.urls()
            .iter()
            .all(|u| u.starts_with("https://api.discogs.com/"))
    );
}

#[tokio::test]
async fn nothing_on_discogs_is_one_request_and_no_best() {
    let (discogs, log) = source();
    let lookup = discogs
        .lookup("Ianuaria & Muscaria", "Bioport", None)
        .await
        .unwrap();
    assert!(lookup.best.is_none());
    assert!(lookup.candidates.is_empty());
    assert_eq!(log.count(), 1);
}

// --- SoundCloudTests ---

#[test]
fn only_track_pages_are_accepted() {
    for (input, expected) in [
        (
            "https://soundcloud.com/codex-spiralis/something-different",
            Some("https://soundcloud.com/codex-spiralis/something-different"),
        ),
        (
            "soundcloud.com/Gidra/spider-skunk-edit-4?in=x",
            Some("https://soundcloud.com/gidra/spider-skunk-edit-4"),
        ),
        (
            "https://m.soundcloud.com/gidra/viral-virus",
            Some("https://soundcloud.com/gidra/viral-virus"),
        ),
        ("https://soundcloud.com/gidra/sets/an-album", None),
        ("https://soundcloud.com/search/sounds", None),
        ("https://soundcloud.com/gidra", None),
        ("https://evil.example/gidra/x", None),
        ("https://on.soundcloud.com/abc", None),
    ] {
        assert_eq!(track_page(Some(input)).as_deref(), expected, "{input}");
    }
}

#[test]
fn guesses_are_the_uploaders_then_the_artist_with_the_title_slug() {
    assert_eq!(
        guesses("Tengri & Jahbo", "Patch Hell", Some("Tengri, Jahbo"), 3),
        [
            "https://soundcloud.com/tengri/patch-hell",
            "https://soundcloud.com/jahbo/patch-hell"
        ]
    );
    assert_eq!(
        guesses("Faeyan", "Le Souffle d'Atlas", Some("Faeyan"), 3),
        ["https://soundcloud.com/faeyan/le-souffle-datlas"]
    );
    assert!(guesses("Seraburayka", "Self R… (truncated)", Some("Syros"), 3).is_empty());
}

#[test]
fn an_oembed_answer_gives_the_track_its_title_and_the_buy_link_in_its_description() {
    let track = parse_oembed(
        &fixture(
            "soundcloud",
            "oembed-codex-spiralis-something-different.json",
        ),
        "https://soundcloud.com/codex-spiralis/something-different",
    )
    .unwrap()
    .unwrap();
    assert_eq!(track.title, "Something Different");
    assert_eq!(track.author.as_deref(), Some("Codex Spiralis"));
    assert_eq!(track.track_id, Some(1_853_600_883));
    assert_eq!(
        track.bandcamp_urls,
        ["https://beatspace-parvati.bandcamp.com/album/uncharted-paths"]
    );
}
