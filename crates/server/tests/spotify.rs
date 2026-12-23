//! `/api/spotify/*` in the real router (ADR 20261222-46), with Spotify answered in process. Every name and id
//! here is made up: no real Spotify content may be in this repository.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use chrono::Duration;
use common::*;
use serde_json::{Value, json};
use server::clock::ManualClock;
use server::spotify::Spotify;
use server::transport::{BoxFuture, OutRequest, OutResponse, Transport, TransportError};

const TOKEN: &str = "fixture-access-token";
const OTHER: &str = "other-user-token";

/// Refresh tokens are `rt-<n>`; with `rotate`, each refresh replaces the last one and ends it.
#[derive(Default)]
struct FakeSpotify {
    requests: Mutex<Vec<OutRequest>>,
    issued: AtomicU32,
    current: AtomicU32,
    rotate: AtomicBool,
    revoked: AtomicBool,
    /// Access tokens below this are refused.
    refuse_below: AtomicU32,
    /// The next Web API answer: status, body, Retry-After.
    refusal: Mutex<Option<(u16, Value)>>,
}

impl FakeSpotify {
    fn refreshes(&self) -> usize {
        self.count("refresh_token")
    }

    fn count(&self, grant: &str) -> usize {
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .filter(|r| {
                r.form_fields()
                    .contains(&("grant_type".to_owned(), grant.to_owned()))
            })
            .count()
    }

    fn api_urls(&self) -> Vec<String> {
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .filter(|r| r.url.starts_with("https://api.spotify.com/"))
            .map(|r| r.url.clone())
            .collect()
    }

    fn token(&self, refresh: Option<u32>) -> OutResponse {
        let n = self.issued.fetch_add(1, Ordering::SeqCst) + 1;
        let mut body = json!({ "access_token": format!("at-{n}"), "token_type": "Bearer", "expires_in": 3600 });
        if let Some(rt) = refresh {
            body["refresh_token"] = format!("rt-{rt}").into();
        }
        OutResponse::new(StatusCode::OK, body.to_string())
    }

    fn answer(&self, request: &OutRequest) -> OutResponse {
        let auth = request.headers[http::header::AUTHORIZATION]
            .to_str()
            .unwrap();
        let field = |k: &str| {
            request
                .form_fields()
                .into_iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v)
                .unwrap_or_default()
        };
        let error = |status: u16, body: Value| {
            OutResponse::new(StatusCode::from_u16(status).unwrap(), body.to_string())
        };
        if request.url == "https://accounts.spotify.com/api/token" {
            // base64("spotify-client:spotify-secret")
            assert_eq!(auth, "Basic c3BvdGlmeS1jbGllbnQ6c3BvdGlmeS1zZWNyZXQ=");
            if field("grant_type") == "authorization_code" {
                assert_eq!(
                    field("redirect_uri"),
                    "https://app.example/api/spotify/callback"
                );
                if field("code") != "good-code" {
                    return error(400, json!({ "error": "invalid_grant" }));
                }
                let rt = self.current.fetch_add(1, Ordering::SeqCst) + 1;
                return self.token(Some(rt));
            }
            let current = self.current.load(Ordering::SeqCst);
            if self.revoked.load(Ordering::SeqCst)
                || field("refresh_token") != format!("rt-{current}")
            {
                return error(400, json!({ "error": "invalid_grant" }));
            }
            if self.rotate.load(Ordering::SeqCst) {
                self.current.store(current + 1, Ordering::SeqCst);
                return self.token(Some(current + 1));
            }
            return self.token(None);
        }
        let n: u32 = auth.strip_prefix("Bearer at-").unwrap().parse().unwrap();
        if n < self.refuse_below.load(Ordering::SeqCst) {
            return error(401, json!({ "error": { "status": 401 } }));
        }
        if let Some((status, body)) = self.refusal.lock().unwrap().clone() {
            let mut r = error(status, body);
            r.headers
                .insert(http::header::RETRY_AFTER, "7".parse().unwrap());
            return r;
        }
        let url = url::Url::parse(&request.url).unwrap();
        let body = match url.path() {
            "/v1/me/playlists" => json!({ "total": 1, "next": null, "items": [
                { "id": "pl1", "name": "Made up list", "owner": { "display_name": "Tester" }, "items": { "total": 1 },
                  "external_urls": { "spotify": "https://open.spotify.com/playlist/pl1" } } ] }),
            "/v1/playlists/pl1/items" => json!({ "total": 250, "next": "more", "items": [
                { "is_local": false, "item": { "type": "track", "name": "Made up song", "artists": [{ "name": "Nobody" }],
                  "album": { "name": "None" }, "duration_ms": 1000, "secret_extra": "dropped",
                  "external_urls": { "spotify": "https://open.spotify.com/track/t1" } } } ] }),
            "/v1/me/tracks" => json!({ "total": 0, "next": null, "items": [] }),
            _ => return error(404, json!({})),
        };
        OutResponse::new(StatusCode::OK, body.to_string())
    }
}

impl Transport for FakeSpotify {
    fn send(&self, request: OutRequest) -> BoxFuture<'_, Result<OutResponse, TransportError>> {
        Box::pin(async move {
            let response = self.answer(&request);
            self.requests.lock().unwrap().push(request);
            // Let concurrent requests overlap.
            tokio::task::yield_now().await;
            Ok(response)
        })
    }
}

struct Setup {
    host: Host,
    spotify: Arc<FakeSpotify>,
    clock: Arc<ManualClock>,
}

fn settings() -> Vec<(String, String)> {
    let mut s = on(600);
    // Both fake users may use the app, so sessions can be tried with the other's account.
    s.retain(|(k, _)| k != "RemoteAuth:AllowedUsers");
    for (k, v) in [
        ("RemoteAuth:AllowedUsers", "toni;mallory"),
        ("Spotify:ClientId", "spotify-client"),
        ("Spotify:ClientSecret", "spotify-secret"),
        (
            "Spotify:RedirectUri",
            "https://app.example/api/spotify/callback",
        ),
    ] {
        s.push((k.into(), v.into()));
    }
    s
}

fn setup() -> Setup {
    let spotify = Arc::new(FakeSpotify::default());
    let clock = manual_clock(2026, 12, 22, 12);
    let (transport, c) = (spotify.clone(), clock.clone());
    let host = host_with(&settings(), move |state| {
        state.spotify = Arc::new(Spotify::new(&config(&settings()), transport, c.clone()).unwrap());
        state.clock = c;
    });
    Setup {
        host,
        spotify,
        clock,
    }
}

fn cookie_of(response: &Response<Body>, name: &str) -> Option<String> {
    response
        .headers()
        .get_all(http::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(&format!("{name}=")))
        .map(str::to_owned)
}

fn value_of(cookie: &str) -> String {
    let pair = cookie.split(';').next().unwrap();
    pair.split_once('=').unwrap().1.to_owned()
}

impl Setup {
    async fn api(
        &self,
        method: &str,
        path: &str,
        token: &str,
        extra: &[(&str, &str)],
        body: Option<Value>,
    ) -> Response<Body> {
        let mut r = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "app.example")
            .header("authorization", format!("Bearer {token}"));
        for (k, v) in extra {
            r = r.header(*k, *v);
        }
        let body = match body {
            Some(b) => {
                r = r.header("content-type", "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        self.host.send(r.body(body).unwrap()).await
    }

    /// `(state, poll_secret, link cookie)`.
    async fn start(&self, web: bool) -> (String, String, Option<String>) {
        let (state, secret, link, _) = self.start_with_code(web).await;
        (state, secret, link)
    }

    async fn start_with_code(&self, web: bool) -> (String, String, Option<String>, String) {
        let origin: &[(&str, &str)] = if web {
            &[("origin", "https://app.example")]
        } else {
            &[]
        };
        let r = self
            .api("POST", "/api/spotify/connect", TOKEN, origin, None)
            .await;
        assert_eq!(r.status(), StatusCode::OK);
        let link = cookie_of(&r, "tgd_spotify_link");
        let body = body_json(r).await;
        let url = url::Url::parse(body["authorize_url"].as_str().unwrap()).unwrap();
        assert_eq!(url.host_str(), Some("accounts.spotify.com"));
        let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(query["scope"], "playlist-read-private user-library-read");
        assert_eq!(query["show_dialog"], "true");
        assert!(!url.as_str().contains(body["poll_secret"].as_str().unwrap()));
        (
            query["state"].clone(),
            body["poll_secret"].as_str().unwrap().to_owned(),
            link,
            body["code"].as_str().unwrap().to_owned(),
        )
    }

    async fn collect(&self, secret: &str, token: &str, web: bool) -> Response<Body> {
        let origin: &[(&str, &str)] = if web {
            &[("origin", "https://app.example")]
        } else {
            &[]
        };
        self.api(
            "POST",
            "/api/spotify/collect",
            token,
            origin,
            Some(json!({ "poll_secret": secret })),
        )
        .await
    }

    async fn callback(&self, query: &str, cookie: Option<&str>) -> Response<Body> {
        let mut r = get(&format!("/api/spotify/callback?{query}"));
        if let Some(c) = cookie {
            r = r.header("cookie", c);
        }
        self.host.send(r.body(Body::empty()).unwrap()).await
    }

    /// A browser's whole sign-in; the `tgd_spotify` cookie's value.
    async fn connect_web(&self) -> String {
        let (state, secret, link) = self.start(true).await;
        let link = format!("tgd_spotify_link={}", value_of(&link.unwrap()));
        let r = self
            .callback(&format!("code=good-code&state={state}"), Some(&link))
            .await;
        assert_eq!(r.status(), StatusCode::OK);
        assert!(body_string(r).await.contains("Spotify is connected"));
        let r = self.collect(&secret, TOKEN, true).await;
        let cookie = cookie_of(&r, "tgd_spotify").unwrap();
        for part in [
            "max-age=15552000",
            "path=/api/spotify",
            "secure",
            "samesite=strict",
            "httponly",
        ] {
            assert!(cookie.contains(part), "{part}");
        }
        let body = body_json(r).await;
        assert_eq!(
            body,
            json!({ "status": "connected" }),
            "a browser never sees the session"
        );
        value_of(&cookie)
    }

    async fn playlist(&self, path: &str, id: &str, session: &str) -> Response<Body> {
        let cookie = format!("tgd_spotify={session}");
        let body = json!({ "id": id });
        self.api("POST", path, TOKEN, &[("cookie", &cookie)], Some(body))
            .await
    }

    async fn list(&self, path: &str, session: &str) -> Response<Body> {
        let cookie = format!("tgd_spotify={session}");
        self.api("GET", path, TOKEN, &[("cookie", &cookie)], None)
            .await
    }
}

#[tokio::test]
async fn without_a_client_it_is_off() {
    let host = host(&on(600));
    let r = host
        .send(get("/api/spotify/config").body(Body::empty()).unwrap())
        .await;
    assert_eq!(body_json(r).await, json!({ "available": false }));
    let r = host
        .send(
            post("/api/spotify/connect")
                .header("authorization", format!("Bearer {TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn the_endpoint_seams_refuse_to_start_outside_development() {
    for key in [
        "Spotify:AuthorizeEndpoint",
        "Spotify:TokenEndpoint",
        "Spotify:ApiBase",
    ] {
        let mut s = settings();
        s.retain(|(k, _)| k != "RemoteAuth:FakeUsers");
        s.push((key.into(), "http://127.0.0.1:1".into()));
        s.push(("ASPNETCORE_ENVIRONMENT".into(), "Production".into()));
        let made = Spotify::new(
            &config(&s),
            Arc::new(FakeSpotify::default()),
            manual_clock(2026, 12, 22, 12),
        );
        assert!(made.is_err(), "{key}");
    }
}

#[tokio::test]
async fn a_browser_connects_and_reads_its_lists() {
    let s = setup();
    let session = s.connect_web().await;
    let r = s.list("/api/spotify/status", &session).await;
    let status = body_json(r).await;
    assert_eq!(status["connected"], true);
    assert_eq!(
        status["expires_at"],
        at(&*s.clock).timestamp() + 180 * 86_400
    );

    let r = s.list("/api/spotify/playlists", &session).await;
    assert_eq!(r.headers()["cache-control"], "no-store");
    assert_eq!(cookie_of(&r, "tgd_spotify"), None, "nothing changed");
    assert_eq!(
        body_json(r).await["page"]["items"][0]["name"],
        "Made up list"
    );

    let r = s
        .playlist("/api/spotify/playlist?offset=100", "pl1", &session)
        .await;
    let body = body_string(r).await;
    assert!(!body.contains("secret_extra"));
    let page = serde_json::from_str::<Value>(&body).unwrap()["page"].clone();
    assert_eq!(page["next"], 101);
    assert_eq!(page["items"][0]["kind"], "track");
    assert_eq!(
        s.spotify.api_urls()[1],
        "https://api.spotify.com/v1/playlists/pl1/items?limit=100&offset=100"
    );
    assert_eq!(
        s.spotify.refreshes(),
        0,
        "the exchange's access token is used"
    );
}

#[tokio::test]
async fn every_list_needs_the_google_account_and_its_own_session() {
    let s = setup();
    let session = s.connect_web().await;
    let cookie = format!("tgd_spotify={session}");
    let path = "/api/spotify/playlists";
    let r = s
        .host
        .send(
            get(path)
                .header("cookie", &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    // Another allowed account with a copy of the session.
    let r = s
        .api("GET", path, OTHER, &[("cookie", &cookie)], None)
        .await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    assert_eq!(body_json(r).await["error"], "not_connected");
    // The Google session's seal does not open as Spotify's, nor garbage.
    for bad in ["garbage", &session.replacen("p1.", "s1.", 1)] {
        assert_eq!(s.list(path, bad).await.status(), StatusCode::CONFLICT);
    }
    for bad in [
        "/api/spotify/liked?offset=-1",
        "/api/spotify/liked?offset=x",
    ] {
        assert_eq!(
            s.list(bad, &session).await.status(),
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    let r = s
        .playlist("/api/spotify/playlist", "a/../b", &session)
        .await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert!(s.spotify.api_urls().is_empty());
}

#[tokio::test]
async fn posts_from_another_site_are_refused() {
    let s = setup();
    for path in ["connect", "collect", "disconnect"] {
        let r = s
            .api(
                "POST",
                &format!("/api/spotify/{path}"),
                TOKEN,
                &[("origin", "https://evil.example")],
                Some(json!({ "poll_secret": "x" })),
            )
            .await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "{path}");
    }
}

#[tokio::test]
async fn the_android_app_connects_through_another_browser_that_confirms() {
    let s = setup();
    let (state, secret, link, code) = s.start_with_code(false).await;
    assert_eq!(link, None);
    let r = s
        .callback(&format!("code=good-code&state={state}"), None)
        .await;
    let html = body_string(r).await;
    assert!(
        html.contains("Connect Spotify?") && html.contains(&code),
        "{html}"
    );
    assert_eq!(
        s.spotify.count("authorization_code"),
        0,
        "nothing before the confirmation"
    );
    assert_eq!(
        body_json(s.collect(&secret, TOKEN, false).await).await["status"],
        "pending"
    );

    let approve = |origin: &'static str| {
        post("/api/spotify/approve")
            .header("origin", origin)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(format!("state={state}")))
            .unwrap()
    };
    assert_eq!(
        s.host.send(approve("https://evil.example")).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        s.host.send(approve("http://localhost")).await.status(),
        StatusCode::OK
    );
    // A second click finds nothing to approve.
    assert_eq!(
        s.host.send(approve("http://localhost")).await.status(),
        StatusCode::BAD_REQUEST
    );

    let r = s.collect(&secret, TOKEN, false).await;
    assert_eq!(cookie_of(&r, "tgd_spotify"), None);
    let session = body_json(r).await["session"].as_str().unwrap().to_owned();
    assert!(session.starts_with("p1."));
    let r = s
        .api(
            "GET",
            "/api/spotify/liked",
            TOKEN,
            &[("x-spotify-session", &session)],
            None,
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_refused_or_failed_sign_in_is_reported() {
    let s = setup();
    for (query, reason) in [
        ("error=access_denied", "denied"),
        ("code=bad-code", "exchange_failed"),
    ] {
        let (state, secret, link) = s.start(true).await;
        let link = format!("tgd_spotify_link={}", value_of(&link.unwrap()));
        s.callback(&format!("{query}&state={state}"), Some(&link))
            .await;
        let body = body_json(s.collect(&secret, TOKEN, true).await).await;
        assert_eq!(body, json!({ "status": "failed", "reason": reason }));
    }
    assert_eq!(
        s.callback("code=good-code&state=unknown", None)
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn a_replaced_refresh_token_reaches_the_session_and_the_old_one_still_finds_it() {
    let s = setup();
    let first = s.connect_web().await;
    s.spotify.rotate.store(true, Ordering::SeqCst);
    s.clock.advance(Duration::hours(1));
    // Two at once with the same session: one refresh, and both get the replacement.
    let (a, b) = tokio::join!(
        s.list("/api/spotify/playlists", &first),
        s.list("/api/spotify/liked", &first)
    );
    assert_eq!((a.status(), b.status()), (StatusCode::OK, StatusCode::OK));
    assert_eq!(s.spotify.refreshes(), 1);
    let second = value_of(&cookie_of(&a, "tgd_spotify").unwrap());
    assert!(cookie_of(&b, "tgd_spotify").is_some());
    // The cookie still ends 180 days after the sign-in, not after the refresh.
    assert!(
        cookie_of(&a, "tgd_spotify")
            .unwrap()
            .contains(&format!("max-age={}", 180 * 86_400 - 3600))
    );

    s.clock.advance(Duration::hours(1));
    assert_eq!(
        s.list("/api/spotify/playlists", &second).await.status(),
        StatusCode::OK
    );
    // A tab that never saw the replacements.
    assert_eq!(
        s.list("/api/spotify/playlists", &first).await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_refused_access_token_is_refreshed_once() {
    let s = setup();
    let session = s.connect_web().await;
    s.spotify.refuse_below.store(2, Ordering::SeqCst);
    assert_eq!(
        s.list("/api/spotify/liked", &session).await.status(),
        StatusCode::OK
    );
    s.spotify.refuse_below.store(99, Ordering::SeqCst);
    let r = s.list("/api/spotify/liked", &session).await;
    assert_eq!(body_json(r).await["error"], "reconnect");
    assert_eq!(s.spotify.refreshes(), 2);
}

#[tokio::test]
async fn an_ended_connection_asks_to_reconnect_and_clears_the_cookie() {
    let s = setup();
    let session = s.connect_web().await;
    s.spotify.revoked.store(true, Ordering::SeqCst);
    s.clock.advance(Duration::hours(1));
    let r = s.list("/api/spotify/liked", &session).await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    assert!(cookie_of(&r, "tgd_spotify").unwrap().contains("max-age=0"));
    assert_eq!(body_json(r).await["error"], "reconnect");
    // 180 days after the sign-in the session is over without asking Spotify.
    s.clock.advance(Duration::days(180));
    let asked = s.spotify.refreshes();
    assert_eq!(
        body_json(s.list("/api/spotify/status", &session).await).await["connected"],
        false
    );
    assert_eq!(s.spotify.refreshes(), asked);
}

#[tokio::test]
async fn spotifys_refusals_keep_their_meaning_and_are_not_retried() {
    let s = setup();
    let session = s.connect_web().await;
    for (status, body, want, code) in [
        (403, json!({}), StatusCode::FORBIDDEN, "spotify_forbidden"),
        (404, json!({}), StatusCode::NOT_FOUND, "not_found"),
        (
            429,
            json!({}),
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
        ),
        (
            429,
            json!({ "reason": "QUOTA_EXCEEDED" }),
            StatusCode::TOO_MANY_REQUESTS,
            "quota",
        ),
        (500, json!({}), StatusCode::BAD_GATEWAY, "upstream"),
        (
            200,
            json!({ "surprise": 1 }),
            StatusCode::BAD_GATEWAY,
            "upstream",
        ),
    ] {
        *s.spotify.refusal.lock().unwrap() = Some((status, body));
        let before = s.spotify.api_urls().len();
        let r = s.list("/api/spotify/liked", &session).await;
        assert_eq!(r.status(), want, "{code}");
        let answer = body_json(r).await;
        assert_eq!(answer["error"], code);
        if code == "rate_limited" {
            assert_eq!(answer["retry_after"], 7);
        }
        assert_eq!(s.spotify.api_urls().len(), before + 1);
    }
}

#[tokio::test]
async fn disconnect_forgets_the_session() {
    let s = setup();
    let session = s.connect_web().await;
    let cookie = format!("tgd_spotify={session}");
    let r = s
        .api(
            "POST",
            "/api/spotify/disconnect",
            TOKEN,
            &[("origin", "https://app.example"), ("cookie", &cookie)],
            None,
        )
        .await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    assert!(cookie_of(&r, "tgd_spotify").unwrap().contains("max-age=0"));
    // Nothing is left in memory: a request with the old cookie would have to refresh.
    s.list("/api/spotify/liked", &session).await;
    assert_eq!(s.spotify.refreshes(), 1);
}
