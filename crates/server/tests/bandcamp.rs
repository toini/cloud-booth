//! Bandcamp: which URLs the server may fetch (`BandcampUrlsTests.cs`), parsing the pages recorded in
//! spike S1 (`BandcampParserTests.cs`), and politeness and caching (`BandcampSourceTests.cs`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use chrono::{DateTime, TimeZone, Utc};
use common::*;
use server::clock::ManualClock;
use server::discover::bandcamp_parser::{parse_music_page, parse_release, split_title};
use server::discover::bandcamp_source::BandcampSource;
use server::discover::bandcamp_urls::{is_stream_url, music_page, release_page};
use server::discover::fetcher::{FetchError, USER_AGENT};
use server::transport::{OutRequest, OutResponse};
use url::Url;

// --- BandcampUrlsTests ---

#[test]
fn music_page_is_normalised() {
    for (input, expected) in [
        (
            "https://carnivorrecords.bandcamp.com",
            "https://carnivorrecords.bandcamp.com/music",
        ),
        (
            "http://carnivorrecords.bandcamp.com/",
            "https://carnivorrecords.bandcamp.com/music",
        ),
        (
            "https://CarnivorRecords.bandcamp.com/album/internal-motion?x=1",
            "https://carnivorrecords.bandcamp.com/music",
        ),
        (
            "carnivorrecords.bandcamp.com/music",
            "https://carnivorrecords.bandcamp.com/music",
        ),
        (
            "carnivorrecords",
            "https://carnivorrecords.bandcamp.com/music",
        ),
    ] {
        assert_eq!(
            music_page(Some(input)).as_deref(),
            Some(expected),
            "{input}"
        );
    }
}

#[test]
fn not_a_music_page() {
    for input in [
        "https://bandcamp.com/search?q=x",
        "https://bandcamp.com/toini",
        "https://www.bandcamp.com/",
        "https://evil.example.com/x.bandcamp.com",
        "https://x.bandcamp.com.evil.example/",
        "https://x.bandcamp.com:8443/",
        "https://user@x.bandcamp.com/",
        "ftp://x.bandcamp.com/",
        "https://t4.bandcamp.com/",
        "",
    ] {
        assert_eq!(music_page(Some(input)), None, "{input}");
    }
    assert_eq!(music_page(None), None);
}

#[test]
fn release_page_is_normalised() {
    assert_eq!(
        release_page(Some(
            "https://darkersounds.bandcamp.com/album/shadow-alliance-ep"
        ))
        .as_deref(),
        Some("https://darkersounds.bandcamp.com/album/shadow-alliance-ep")
    );
    assert_eq!(
        release_page(Some(
            "darkersounds.bandcamp.com/track/joint-listening-post/?from=x#t"
        ))
        .as_deref(),
        Some("https://darkersounds.bandcamp.com/track/joint-listening-post")
    );
}

#[test]
fn not_a_release_page() {
    for input in [
        "https://darkersounds.bandcamp.com/music",
        "https://darkersounds.bandcamp.com/api/x/album/y",
        "https://darkersounds.bandcamp.com/album/../api",
        "https://bandcamp.com/album/x",
        "https://example.com/album/x",
    ] {
        assert_eq!(release_page(Some(input)), None, "{input}");
    }
}

#[test]
fn stream_urls() {
    assert!(is_stream_url(Some(
        "https://t4.bcbits.com/stream/abc/mp3-128/1?p=0"
    )));
    assert!(!is_stream_url(Some("http://t4.bcbits.com/stream/abc")));
    assert!(!is_stream_url(Some(
        "https://bcbits.com.evil.example/stream"
    )));
    assert!(!is_stream_url(Some("https://example.com/")));
}

// --- BandcampParserTests ---

fn url(s: &str) -> Url {
    Url::parse(s).unwrap()
}

fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, mo, d, h, mi, s).unwrap()
}

#[test]
fn music_page_with_every_release_rendered() {
    let items = parse_music_page(
        &fixture("bandcamp", "carnivorrecords-music.html"),
        &url("https://carnivorrecords.bandcamp.com/music"),
    );
    assert_eq!(items.len(), 10);
    assert_eq!(
        items[0].url,
        "https://carnivorrecords.bandcamp.com/album/feeding-generation-z-ii"
    );
    let internal: Vec<_> = items
        .iter()
        .filter(|i| i.url.ends_with("/album/internal-motion"))
        .collect();
    assert_eq!(internal.len(), 1);
    assert_eq!(internal[0].kind, "album");
    assert_eq!(internal[0].title, "Internal Motion");

    // A single track in the grid, with its artist in the override span.
    let singles: Vec<_> = items.iter().filter(|i| i.kind == "track").collect();
    assert_eq!(singles.len(), 1);
    assert_eq!(
        singles[0].url,
        "https://carnivorrecords.bandcamp.com/track/5am-original-mix"
    );
    assert_eq!(singles[0].title, "5AM (Original Mix)");
    assert_eq!(singles[0].artist.as_deref(), Some("DSSLV & T Y"));
}

#[test]
fn music_page_reads_the_lazy_loaded_releases_too() {
    let items = parse_music_page(
        &fixture("bandcamp", "darkersounds-music.html"),
        &url("https://darkersounds.bandcamp.com/music"),
    );
    // 16 rendered (12 albums, 4 singles) + 43 in data-client-items (spike S1).
    assert_eq!(items.len(), 59);
    assert_eq!(
        items.iter().take(16).filter(|i| i.kind == "track").count(),
        4
    );
    assert_eq!(
        items[0].url,
        "https://darkersounds.bandcamp.com/album/shadow-alliance-ep"
    );
    assert_eq!(items[0].id, Some(58_158_226));
    let lazy: Vec<_> = items
        .iter()
        .filter(|i| i.url.ends_with("/album/ds043-purgatory-ep"))
        .collect();
    assert_eq!(lazy.len(), 1);
    assert_eq!(lazy[0].artist.as_deref(), Some("Algia"));
    assert_eq!(lazy[0].id, Some(1_122_052_358));
    let distinct: std::collections::HashSet<_> = items.iter().map(|i| &i.url).collect();
    assert_eq!(distinct.len(), items.len());
}

#[test]
fn album_page() {
    let r = parse_release(
        &fixture("bandcamp", "darkersounds-album-shadow-alliance-ep.html"),
        &url("https://darkersounds.bandcamp.com/album/shadow-alliance-ep"),
    )
    .unwrap();
    assert_eq!(r.kind, "album");
    assert_eq!(r.id, 58_158_226);
    assert_eq!(r.title, "Shadow Alliance EP");
    assert_eq!(r.artist, "Hefty");
    assert_eq!(r.label.as_deref(), Some("Darker Sounds"));
    assert_eq!(
        r.label_url.as_deref(),
        Some("https://darkersounds.bandcamp.com")
    );
    assert_eq!(r.release_date, Some(utc(2025, 11, 9, 18, 21, 12)));
    assert!(r.tags.iter().any(|t| t == "Hard Techno"));
    assert_eq!(r.streaming_limit, Some(3));
    assert_eq!(r.album_url, None);

    assert_eq!(r.tracks.len(), 5);
    let first = &r.tracks[0];
    assert_eq!(first.track_id, 2_927_639_579);
    assert_eq!(first.number, Some(1));
    assert_eq!(first.title, "Joint Listening Post");
    assert_eq!(first.artist, "Hefty");
    assert_eq!(
        first.track_url.as_deref(),
        Some("https://darkersounds.bandcamp.com/track/joint-listening-post")
    );
    assert!(is_stream_url(first.stream_url.as_deref()));
    // token=<unix expiry>_<sig>: fetch time + 24 h.
    assert_eq!(
        first.stream_expires,
        Utc.timestamp_opt(1_793_013_747, 0).single()
    );
}

#[test]
fn track_page_maps_to_its_release() {
    let r = parse_release(
        &fixture("bandcamp", "darkersounds-track-joint-listening-post.html"),
        &url("https://darkersounds.bandcamp.com/track/joint-listening-post"),
    )
    .unwrap();
    assert_eq!(r.kind, "track");
    assert_eq!(
        r.album_url.as_deref(),
        Some("https://darkersounds.bandcamp.com/album/shadow-alliance-ep")
    );
    assert_eq!(r.release_date, Some(utc(2025, 11, 9, 18, 21, 12)));
    assert_eq!(r.tracks.len(), 1);
    assert_eq!(r.tracks[0].title, "Joint Listening Post");
    assert_eq!(
        r.tracks[0].track_url.as_deref(),
        Some("https://darkersounds.bandcamp.com/track/joint-listening-post")
    );
}

#[test]
fn numbered_artist_dash_title_is_split_into_artist_and_title() {
    let r = parse_release(
        &fixture("bandcamp", "carnivorrecords-album-internal-motion.html"),
        &url("https://carnivorrecords.bandcamp.com/album/internal-motion"),
    )
    .unwrap();
    assert_eq!(r.label.as_deref(), Some("Carnivor Records"));
    assert_eq!(r.release_date, Some(utc(2020, 8, 19, 0, 0, 0)));
    // "01. obwigszyh - 1616 (Original Mix)" with no track artist.
    assert_eq!(r.tracks[0].title, "1616 (Original Mix)");
    assert_eq!(r.tracks[0].artist, "obwigszyh");
    let titles: Vec<_> = r.tracks.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(
        titles,
        [
            "1616 (Original Mix)",
            "Internal Motion (Original Mix)",
            "Burnt Side (Original Mix)",
            "Track 4 (Original Mix)"
        ]
    );
}

#[test]
fn split_title_cases() {
    for (raw, track_artist, release_artist, title, artist) in [
        ("1616", None, "Release Artist", "1616", "Release Artist"),
        ("01. A - B", None, "X", "B", "A"),
        ("A - B (Remix)", None, "X", "B (Remix)", "A"),
        ("Title", Some("Own Artist"), "X", "Title", "Own Artist"),
    ] {
        assert_eq!(
            split_title(raw, track_artist, release_artist),
            (title.to_owned(), artist.to_owned()),
            "{raw}"
        );
    }
}

#[test]
fn a_page_without_release_data_is_none_not_a_panic() {
    let page = url("https://x.bandcamp.com/album/y");
    assert!(parse_release("<html><body>Not found</body></html>", &page).is_none());
    assert!(parse_release("<div data-tralbum=\"{broken\"></div>", &page).is_none());
    assert!(parse_music_page("<html></html>", &url("https://x.bandcamp.com/music")).is_empty());
}

// --- BandcampSourceTests ---

fn by_path(r: &OutRequest) -> OutResponse {
    match Url::parse(&r.url).unwrap().path() {
        "/music" => OutResponse::new(
            StatusCode::OK,
            fixture("bandcamp", "carnivorrecords-music.html"),
        ),
        "/album/internal-motion" => OutResponse::new(
            StatusCode::OK,
            fixture("bandcamp", "carnivorrecords-album-internal-motion.html"),
        ),
        _ => OutResponse::new(StatusCode::NOT_FOUND, ""),
    }
}

struct Made {
    source: BandcampSource,
    store: Arc<Store>,
    clock: Arc<ManualClock>,
    waits: Waits,
}

fn make(cap: u32, answer: fn(&OutRequest) -> OutResponse) -> Made {
    // The recorded stream URLs expire at 1793015596 (2026-10-26 11:53 UTC).
    let clock = ManualClock::new(
        Utc.timestamp_opt(1_793_015_596, 0).unwrap() - chrono::Duration::hours(20),
    );
    let store = Store::new(answer);
    let (fetcher, waits) = polite(store.clone(), clock.clone(), 2.0, cap);
    Made {
        source: BandcampSource::new(fetcher, clock.clone()),
        store,
        clock,
        waits,
    }
}

const MUSIC: &str = "https://carnivorrecords.bandcamp.com/music";
const RELEASE: &str = "https://carnivorrecords.bandcamp.com/album/internal-motion";

#[tokio::test]
async fn requests_are_spaced_two_seconds_apart_and_carry_an_honest_user_agent() {
    let m = make(500, by_path);
    m.source.list_releases(MUSIC, false).await.unwrap();
    m.source.get_release(RELEASE, false).await.unwrap();
    assert_eq!(m.store.count(), 2);
    assert_eq!(*m.waits.lock().unwrap(), [Duration::from_secs(2)]);
    for r in m.store.requests.lock().unwrap().iter() {
        assert_eq!(r.headers["user-agent"], USER_AGENT);
    }
}

#[tokio::test]
async fn concurrent_callers_queue_rather_than_burst() {
    let m = make(500, by_path);
    let urls: Vec<String> = (0..4)
        .map(|i| format!("https://label{i}.bandcamp.com/music"))
        .collect();
    let all =
        futures_util::future::join_all(urls.iter().map(|u| m.source.list_releases(u, false))).await;
    assert!(all.iter().all(Result::is_ok));
    assert_eq!(m.store.count(), 4);
    assert_eq!(m.waits.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_second_look_within_the_day_is_served_from_cache() {
    let m = make(500, by_path);
    let first = m.source.list_releases(MUSIC, false).await.unwrap();
    m.clock.advance(chrono::Duration::hours(23));
    let second = m.source.list_releases(MUSIC, false).await.unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(m.store.count(), 1);

    m.source.list_releases(MUSIC, true).await.unwrap();
    assert_eq!(m.store.count(), 2);

    m.clock.advance(chrono::Duration::hours(25));
    m.source.list_releases(MUSIC, false).await.unwrap();
    assert_eq!(m.store.count(), 3);
}

#[tokio::test]
async fn stream_urls_are_refetched_only_when_close_to_expiry() {
    let m = make(500, by_path);
    let url = m
        .source
        .stream_url(RELEASE, 1_402_866_115)
        .await
        .unwrap()
        .unwrap();
    assert!(url.starts_with("https://t4.bcbits.com/stream/"));
    m.source.stream_url(RELEASE, 776_289_323).await.unwrap();
    assert_eq!(m.store.count(), 1);

    // Metadata is still fresh, but the streams are within an hour of expiring.
    m.clock.advance(chrono::Duration::minutes(19 * 60 + 30));
    m.source.get_release(RELEASE, false).await.unwrap();
    assert_eq!(m.store.count(), 1);
    m.source.stream_url(RELEASE, 1_402_866_115).await.unwrap();
    assert_eq!(m.store.count(), 2);
}

#[tokio::test]
async fn unknown_track_has_no_stream() {
    let m = make(500, by_path);
    assert_eq!(m.source.stream_url(RELEASE, 42).await.unwrap(), None);
}

#[tokio::test]
async fn the_daily_cap_refuses_and_resets_the_next_day() {
    let m = make(2, by_path);
    m.source
        .list_releases("https://a.bandcamp.com/music", false)
        .await
        .unwrap();
    m.source
        .list_releases("https://b.bandcamp.com/music", false)
        .await
        .unwrap();
    let refused = m
        .source
        .list_releases("https://c.bandcamp.com/music", false)
        .await;
    assert!(matches!(refused, Err(FetchError::Cap(_))));
    assert_eq!(m.store.count(), 2);

    let tomorrow = m
        .clock_now()
        .date_naive()
        .succ_opt()
        .unwrap()
        .and_hms_opt(0, 1, 0)
        .unwrap()
        .and_utc();
    m.clock.set(tomorrow);
    m.source
        .list_releases("https://c.bandcamp.com/music", false)
        .await
        .unwrap();
    assert_eq!(m.store.count(), 3);
    assert_eq!(m.source.fetcher.used_today(), 1);
}

#[tokio::test]
async fn a_store_error_surfaces_with_its_status() {
    let m = make(500, |_| OutResponse::new(StatusCode::NOT_FOUND, ""));
    let e = m.source.list_releases(MUSIC, false).await.unwrap_err();
    assert!(matches!(e, FetchError::Failed { status: 404, .. }), "{e:?}");
}

impl Made {
    fn clock_now(&self) -> DateTime<Utc> {
        at(self.clock.as_ref())
    }
}
