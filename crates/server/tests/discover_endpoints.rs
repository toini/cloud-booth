//! The discover and crate endpoints in the real router, with the stores replaced by recorded answers
//! (`DiscoverEndpointTests.cs`, `CrateEndpointTests.cs`, ADR 20261025-54 §12: no live calls). The
//! FakeUsers seam maps the fixture token to the allowlisted user.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::*;
use server::clock::ManualClock;
use server::discover::bandcamp_source::BandcampSource;
use server::discover::bandcamp_urls::is_stream_url;
use server::discover::discogs::{self, DiscogsSource};
use server::discover::soundcloud::{self, SoundCloudSource};
use server::discover::{self as discover_mod};

struct Stores {
    host: Host,
    bandcamp: Arc<Recorded>,
    crates: Arc<Recorded>,
}

fn stores() -> Stores {
    let bandcamp = Recorded::new(&[
        (
            "https://carnivorrecords.bandcamp.com/music".into(),
            fixture("bandcamp", "carnivorrecords-music.html"),
        ),
        (
            "https://carnivorrecords.bandcamp.com/album/internal-motion".into(),
            fixture("bandcamp", "carnivorrecords-album-internal-motion.html"),
        ),
    ]);
    let crates = Recorded::new(&[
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
            soundcloud::oembed("https://soundcloud.com/codex-spiralis/something-different"),
            fixture(
                "soundcloud",
                "oembed-codex-spiralis-something-different.json",
            ),
        ),
    ]);
    let settings = vec![
        (
            "RemoteAuth:FakeUsers".to_owned(),
            "fixture-access-token=toni".to_owned(),
        ),
        ("RemoteAuth:AllowedUsers".to_owned(), "toni".to_owned()),
    ];
    let (b, c) = (bandcamp.clone(), crates.clone());
    let host = host_with(&settings, move |state| {
        let clock = ManualClock::new(chrono::Utc::now());
        state.bandcamp = BandcampSource::new(polite(b, clock.clone(), 0.0, 500).0, clock.clone());
        state.discogs = DiscogsSource::new(
            polite(c.clone(), clock.clone(), 0.0, 1000)
                .0
                .with_accept("application/json"),
            clock.clone(),
        );
        state.soundcloud = SoundCloudSource::new(
            polite(c, clock.clone(), 0.0, 1000)
                .0
                .with_accept("application/json"),
            clock,
        );
    });
    Stores {
        host,
        bandcamp,
        crates,
    }
}

fn bearer(path: &str, token: Option<&str>) -> Request<Body> {
    let mut b = get(path);
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    b.body(Body::empty()).unwrap()
}

fn toni(path: &str) -> Request<Body> {
    bearer(path, Some("fixture-access-token"))
}

// --- DiscoverEndpointTests ---

#[tokio::test]
async fn release_list_for_the_allowlisted_user() {
    let s = stores();
    let r = s
        .host
        .send(toni(
            "/api/discover/bandcamp/releases?url=carnivorrecords.bandcamp.com",
        ))
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let json = body_json(r).await;
    assert_eq!(json["source"], "bandcamp");
    assert_eq!(json["page"], "https://carnivorrecords.bandcamp.com/music");
    assert_eq!(json["releases"].as_array().unwrap().len(), 10);
}

#[tokio::test]
async fn release_detail_has_no_stream_urls_only_whether_playable() {
    let s = stores();
    let r = s
        .host
        .send(toni("/api/discover/bandcamp/release?url=https://carnivorrecords.bandcamp.com/album/internal-motion"))
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let body = body_string(r).await;
    assert!(!body.contains("bcbits"));
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["label"], "Carnivor Records");
    assert_eq!(json["releaseDate"], "2020-08-19T00:00:00+00:00");
    assert_eq!(json["tracks"][0]["playable"], true);
    assert_eq!(json["tracks"][0]["title"], "1616 (Original Mix)");
}

#[tokio::test]
async fn status_reports_todays_bandcamp_budget() {
    let s = stores();
    s.host
        .send(toni(
            "/api/discover/bandcamp/releases?url=carnivorrecords.bandcamp.com",
        ))
        .await;
    let json = body_json(s.host.send(toni("/api/discover/status")).await).await;
    assert_eq!(
        json,
        serde_json::json!({ "bandcamp": { "usedToday": 1, "dailyCap": 500 } })
    );
}

#[tokio::test]
async fn everyone_else_is_refused_before_anything_is_fetched() {
    let s = stores();
    for (token, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some("someone-else"), StatusCode::FORBIDDEN),
    ] {
        for path in [
            "/api/discover/status",
            "/api/discover/bandcamp/releases?url=carnivorrecords.bandcamp.com",
            "/api/discover/discogs/lookup?artist=A&title=B",
            "/api/discover/soundcloud/find?artist=A&title=B",
        ] {
            assert_eq!(
                s.host.send(bearer(path, token)).await.status(),
                expected,
                "{path}"
            );
        }
    }
    // The scheme is case-insensitive here, as ASP.NET's bearer parsing was.
    let lower = get("/api/discover/status").header("authorization", "bearer fixture-access-token");
    assert_eq!(
        s.host
            .send(lower.body(Body::empty()).unwrap())
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(s.bandcamp.count() + s.crates.count(), 0);
}

#[tokio::test]
async fn urls_outside_the_allowed_shapes_are_refused() {
    let s = stores();
    for path in [
        "/api/discover/bandcamp/releases?url=https://bandcamp.com/search?q=x",
        "/api/discover/bandcamp/releases?url=https://evil.example.com/",
        "/api/discover/bandcamp/release?url=https://carnivorrecords.bandcamp.com/api/x",
    ] {
        assert_eq!(
            s.host.send(toni(path)).await.status(),
            StatusCode::BAD_REQUEST,
            "{path}"
        );
    }
    assert_eq!(s.bandcamp.count(), 0);
}

const TRACK_1616: &str =
    "1402866115?release=https%3A%2F%2Fcarnivorrecords.bandcamp.com%2Falbum%2Finternal-motion";

fn audio(query: &str, cookie: Option<&str>, referer: Option<&str>) -> Request<Body> {
    let mut b = get(&format!("{}{query}", discover_mod::AUDIO_PATH));
    if let Some(c) = cookie {
        b = b.header("cookie", c);
    }
    if let Some(r) = referer {
        b = b.header("referer", r);
    }
    b.body(Body::empty()).unwrap()
}

const COOKIE: Option<&str> = Some("drive_token=fixture-access-token");

#[tokio::test]
async fn audio_redirects_to_the_stream_cdn_and_never_caches() {
    let s = stores();
    let r = s
        .host
        .send(audio(
            TRACK_1616,
            COOKIE,
            Some("http://localhost/discover/H"),
        ))
        .await;
    assert_eq!(r.status(), StatusCode::FOUND);
    let location = r.headers()["location"].to_str().unwrap();
    assert!(is_stream_url(Some(location)));
    assert!(location.contains("/mp3-128/1402866115"));
    assert_eq!(r.headers()["cache-control"], "no-store");
}

#[tokio::test]
async fn an_app_gets_the_stream_address_for_its_bearer_token() {
    let s = stores();
    let ask = |token: &str| {
        get(&format!("{}{TRACK_1616}", discover_mod::AUDIO_PATH))
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    };
    let r = s.host.send(ask("fixture-access-token")).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["cache-control"], "no-store");
    let body = axum::body::to_bytes(r.into_body(), 10_000).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(is_stream_url(json["url"].as_str()));
    let refused = s.host.send(ask("someone-else")).await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn audio_probe_answers_with_a_status_not_a_redirect() {
    let s = stores();
    let ok = s
        .host
        .send(audio(&format!("{TRACK_1616}&probe=1"), COOKIE, None))
        .await;
    assert_eq!(ok.status(), StatusCode::OK);
    let missing = s
        .host
        .send(audio(
            "42?release=https%3A%2F%2Fcarnivorrecords.bandcamp.com%2Falbum%2Finternal-motion&probe=1",
            COOKIE,
            None,
        ))
        .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn audio_needs_the_cookie_and_our_own_pages() {
    let s = stores();
    assert_eq!(
        s.host.send(audio(TRACK_1616, None, None)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        s.host
            .send(audio(
                TRACK_1616,
                COOKIE,
                Some("https://evil.example.com/page")
            ))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    // Unlike the Drive relay, the Cast receiver's origin is not ours here.
    assert_eq!(
        s.host
            .send(audio(
                TRACK_1616,
                COOKIE,
                Some("https://www.gstatic.com/cast")
            ))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        s.host
            .send(audio(
                "1402866115?release=https%3A%2F%2Fevil.example.com%2Falbum%2Fx",
                COOKIE,
                None
            ))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        s.host
            .send(audio("not-a-number?release=x", COOKIE, None))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
}

// --- CrateEndpointTests ---

#[tokio::test]
async fn discogs_lookup_for_the_allowlisted_user() {
    let s = stores();
    let r = s
        .host
        .send(toni(
            "/api/discover/discogs/lookup?artist=Tengri%20%26%20Jahbo&title=Patch%20Hell",
        ))
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let json = body_json(r).await;
    assert_eq!(json["best"]["title"], "Testimony 20");
    assert_eq!(
        json["best"]["bandcampUrls"][0],
        "https://beatspace-parvati.bandcamp.com/music"
    );
    assert_eq!(json["ambiguous"], false);
}

#[tokio::test]
async fn soundcloud_by_url_and_by_guess() {
    let s = stores();
    let by_url = s
        .host
        .send(toni("/api/discover/soundcloud/find?url=https%3A%2F%2Fsoundcloud.com%2Fcodex-spiralis%2Fsomething-different"))
        .await;
    assert_eq!(by_url.status(), StatusCode::OK);
    let json = body_json(by_url).await;
    assert_eq!(json["title"], "Something Different");
    assert_eq!(json["trackId"], 1_853_600_883_i64);

    let guessed = s
        .host
        .send(toni("/api/discover/soundcloud/find?artist=Codex%20Spiralis&title=Something%20Different&uploader=Codex%20Spiralis"))
        .await;
    assert_eq!(guessed.status(), StatusCode::OK);

    let missing = s
        .host
        .send(toni(
            "/api/discover/soundcloud/find?artist=Nobody&title=Nothing",
        ))
        .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn bad_crate_input_is_refused_without_a_request() {
    let s = stores();
    for path in [
        "/api/discover/soundcloud/find?url=https%3A%2F%2Fevil.example%2Fa%2Fb",
        "/api/discover/soundcloud/find?url=https%3A%2F%2Fsoundcloud.com%2Fsearch%3Fq%3Dx",
        "/api/discover/discogs/lookup?artist=&title=x",
        "/api/discover/discogs/lookup?artist=a&title=x&release=not-a-number",
    ] {
        assert_eq!(
            s.host.send(toni(path)).await.status(),
            StatusCode::BAD_REQUEST,
            "{path}"
        );
    }
    assert_eq!(s.crates.count(), 0);
}
