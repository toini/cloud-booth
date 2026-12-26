//! `/api/spotify/*` in the real router (ADR 20261222-46), with Spotify answered in process. Every name and id
//! here is made up: no real Spotify content may be in this repository.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use chrono::Duration;
use common::*;
use serde_json::{Value, json};
use server::auth::cookie::{Payload, Sealer};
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
    store: FakeStore,
}

/// Firestore's document API and the metadata server's token, as far as the server uses them.
#[derive(Default)]
struct FakeStore {
    /// By document name: the fields and the update time.
    documents: Mutex<HashMap<String, (Value, String)>>,
    writes: AtomicU32,
    down: AtomicBool,
    refuse_writes: AtomicBool,
    no_database: AtomicBool,
}

const DATABASE: &str = "projects/test/databases/(default)";

impl FakeStore {
    fn answer(&self, request: &OutRequest) -> Result<OutResponse, TransportError> {
        if self.down.load(Ordering::SeqCst) {
            return Err(TransportError::Failed("down".into()));
        }
        let error = |code: u16, status: &str, message: &str| {
            let body = json!({ "error": { "code": code, "status": status, "message": message } });
            Ok(OutResponse::new(
                StatusCode::from_u16(code).unwrap(),
                body.to_string(),
            ))
        };
        let url = url::Url::parse(&request.url).unwrap();
        if url.host_str() == Some("metadata.google.internal") {
            assert_eq!(request.headers["metadata-flavor"], "Google");
            let body = json!({ "access_token": "store-token", "expires_in": 3600 });
            return Ok(OutResponse::new(StatusCode::OK, body.to_string()));
        }
        assert_eq!(request.headers["authorization"], "Bearer store-token");
        if self.no_database.load(Ordering::SeqCst) {
            return error(404, "NOT_FOUND", "The database (default) does not exist");
        }
        let prefix = format!("/v1/{DATABASE}/documents/spotify_connections/");
        let name = url.path().strip_prefix(&prefix).unwrap().to_owned();
        let mut documents = self.documents.lock().unwrap();
        let held = documents.get(&name).cloned();
        if request.method == http::Method::PATCH {
            if self.refuse_writes.load(Ordering::SeqCst) {
                return error(503, "UNAVAILABLE", "try later");
            }
            let mut mask = Vec::new();
            for (k, v) in url.query_pairs() {
                match (&*k, &held) {
                    ("updateMask.fieldPaths", _) => mask.push(v.into_owned()),
                    ("currentDocument.exists", None) => assert_eq!(v, "false"),
                    ("currentDocument.exists", Some(_)) => {
                        return error(409, "ALREADY_EXISTS", "Document already exists");
                    }
                    ("currentDocument.updateTime", Some((_, t))) if *t == v => {}
                    ("currentDocument.updateTime", Some(_)) => {
                        return error(400, "FAILED_PRECONDITION", "the stored version differs");
                    }
                    ("currentDocument.updateTime", None) => {
                        return error(404, "NOT_FOUND", "No document to update");
                    }
                    other => panic!("{other:?}"),
                }
            }
            let body: Value = serde_json::from_slice(request.body.as_ref().unwrap()).unwrap();
            let n = self.writes.fetch_add(1, Ordering::SeqCst) + 1;
            let at = format!("2026-12-22T12:00:00.{n:06}Z");
            // As Firestore does: what the mask names is set or deleted, the rest stays.
            let mut fields = held.map_or_else(|| json!({}), |(f, _)| f);
            for field in mask {
                match body["fields"].get(&field) {
                    Some(v) => fields[&field] = v.clone(),
                    None => drop(fields.as_object_mut().unwrap().remove(&field)),
                }
            }
            documents.insert(name.clone(), (fields, at));
        }
        match documents.get(&name) {
            Some((fields, at)) => Ok(OutResponse::new(
                StatusCode::OK,
                json!({ "name": name, "fields": fields, "updateTime": at }).to_string(),
            )),
            None => error(404, "NOT_FOUND", "Document \"x\" not found."),
        }
    }

    /// The one document's fields.
    fn only(&self) -> Value {
        let documents = self.documents.lock().unwrap();
        assert_eq!(documents.len(), 1);
        documents.values().next().unwrap().0.clone()
    }

    /// Everything in the store, as text.
    fn text(&self) -> String {
        format!("{:?}", self.documents.lock().unwrap())
    }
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
            if !request.url.contains("spotify.com/") {
                // Let concurrent requests overlap.
                tokio::task::yield_now().await;
                return self.store.answer(&request);
            }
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
        ("Spotify:StoreDatabase", DATABASE),
        (
            "RemoteAuth:TicketSecret",
            "a-ticket-secret-that-is-at-least-32-characters",
        ),
    ] {
        s.push((k.into(), v.into()));
    }
    s
}

fn setup() -> Setup {
    let spotify = Arc::new(FakeSpotify::default());
    instance(&spotify, &manual_clock(2026, 12, 22, 12))
}

/// A server: two of them share the store, as two revisions do during a deploy.
fn instance(spotify: &Arc<FakeSpotify>, clock: &Arc<ManualClock>) -> Setup {
    let (spotify, clock) = (spotify.clone(), clock.clone());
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

/// What a browser or the app held before connections belonged to the person, for Spotify's `rt-1`.
fn old_session(user: &str, issued_at: i64) -> String {
    let mut payload = Payload::new("rt-1", issued_at);
    payload.user = Some(user.to_owned());
    let sealer = Sealer::spotify_device(COOKIE_SECRET, &[]).unwrap();
    sealer.protect(&payload)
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

    /// A browser's whole sign-in.
    async fn connect_web(&self) {
        let (state, secret, link) = self.start(true).await;
        let link = format!("tgd_spotify_link={}", value_of(&link.unwrap()));
        let r = self
            .callback(&format!("code=good-code&state={state}"), Some(&link))
            .await;
        assert_eq!(r.status(), StatusCode::OK);
        assert!(body_string(r).await.contains("Spotify is connected"));
        let r = self.collect(&secret, TOKEN, true).await;
        assert_eq!(cookie_of(&r, "tgd_spotify"), None);
        assert_eq!(body_json(r).await, json!({ "status": "connected" }));
    }

    async fn playlist(&self, path: &str, id: &str) -> Response<Body> {
        self.api("POST", path, TOKEN, &[], Some(json!({ "id": id })))
            .await
    }

    /// As any browser or device of the same Google account asks: with nothing of Spotify's.
    async fn list(&self, path: &str) -> Response<Body> {
        self.api("GET", path, TOKEN, &[], None).await
    }

    async fn status(&self, token: &str, extra: &[(&str, &str)]) -> Value {
        let r = self
            .api("GET", "/api/spotify/status", token, extra, None)
            .await;
        assert_eq!(r.status(), StatusCode::OK);
        body_json(r).await
    }

    async fn disconnect(&self) -> StatusCode {
        self.api("POST", "/api/spotify/disconnect", TOKEN, &[], None)
            .await
            .status()
    }

    async fn user_key(&self) -> String {
        let user = self.host.state.identity.identify(TOKEN).await;
        user.unwrap().user_key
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
        "Spotify:StoreEndpoint",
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
    s.connect_web().await;
    let status = s.status(TOKEN, &[]).await;
    assert_eq!(status["connected"], true);
    assert_eq!(
        status["expires_at"],
        at(&*s.clock).timestamp() + 180 * 86_400
    );

    let r = s.list("/api/spotify/playlists").await;
    assert_eq!(r.headers()["cache-control"], "no-store");
    assert_eq!(
        body_json(r).await["page"]["items"][0]["name"],
        "Made up list"
    );

    let r = s.playlist("/api/spotify/playlist?offset=100", "pl1").await;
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
async fn every_list_needs_the_google_account_that_connected() {
    let s = setup();
    s.connect_web().await;
    let path = "/api/spotify/playlists";
    let r = s.host.send(get(path).body(Body::empty()).unwrap()).await;
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    // Another allowed account, whatever else it sends.
    let mine = old_session(&s.user_key().await, at(&*s.clock).timestamp());
    let cookie = format!("tgd_spotify={mine}");
    for extra in [("cookie", cookie.as_str()), ("x-spotify-session", &mine)] {
        assert_eq!(s.status(OTHER, &[extra]).await["connected"], false);
        let r = s.api("GET", path, OTHER, &[extra], None).await;
        assert_eq!(r.status(), StatusCode::CONFLICT);
        assert_eq!(body_json(r).await["error"], "not_connected");
    }
    for bad in [
        "/api/spotify/liked?offset=-1",
        "/api/spotify/liked?offset=x",
    ] {
        assert_eq!(s.list(bad).await.status(), StatusCode::BAD_REQUEST, "{bad}");
    }
    let r = s.playlist("/api/spotify/playlist", "a/../b").await;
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
    assert_eq!(body_json(r).await, json!({ "status": "connected" }));
    assert_eq!(s.list("/api/spotify/liked").await.status(), StatusCode::OK);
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
async fn the_store_holds_no_token_name_or_address_in_the_clear() {
    let s = setup();
    s.connect_web().await;
    s.list("/api/spotify/playlists").await;
    let text = s.spotify.store.text();
    for secret in ["rt-1", "at-1", "toni", "Made up", "pl1", "tgd_"] {
        assert!(!text.contains(secret), "{secret}");
    }
    let fields = s.spotify.store.only();
    let sealed = fields["sealed"]["stringValue"].as_str().unwrap();
    // Named apart from the old sessions: a stored value never opens as one, nor the other way round.
    assert!(sealed.starts_with("p2."));
    let old = Sealer::spotify_device(COOKIE_SECRET, &[]).unwrap();
    assert_eq!(old.unprotect(Some(&sealed.replacen("p2.", "p1.", 1))), None);
    // Firestore deletes it when the grant ends.
    assert_eq!(fields["expires"]["timestampValue"], "2027-06-20T12:00:00Z");
}

#[tokio::test]
async fn a_replaced_refresh_token_is_stored_once_for_every_device() {
    let s = setup();
    s.connect_web().await;
    s.spotify.rotate.store(true, Ordering::SeqCst);
    s.clock.advance(Duration::hours(1));
    // Two devices at once: one refresh.
    let (a, b) = tokio::join!(
        s.list("/api/spotify/playlists"),
        s.list("/api/spotify/liked")
    );
    assert_eq!((a.status(), b.status()), (StatusCode::OK, StatusCode::OK));
    assert_eq!(s.spotify.refreshes(), 1);
    assert_eq!(s.spotify.store.writes.load(Ordering::SeqCst), 2);
    // The connection still ends 180 days after the sign-in, not after the refresh.
    assert_eq!(
        s.spotify.store.only()["expires"]["timestampValue"],
        "2027-06-20T12:00:00Z"
    );
    // A server that starts now knows only what is stored.
    let next = instance(&s.spotify, &s.clock);
    assert_eq!(
        next.list("/api/spotify/liked").await.status(),
        StatusCode::OK
    );
    assert_eq!(s.spotify.refreshes(), 2);
    // And the first one, whose token was replaced behind its back, reads the store again.
    s.clock.advance(Duration::hours(1));
    assert_eq!(s.list("/api/spotify/liked").await.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_replaced_refresh_token_survives_a_store_that_is_down() {
    let s = setup();
    s.connect_web().await;
    s.spotify.rotate.store(true, Ordering::SeqCst);
    s.clock.advance(Duration::hours(1));
    s.spotify.store.refuse_writes.store(true, Ordering::SeqCst);
    assert_eq!(s.list("/api/spotify/liked").await.status(), StatusCode::OK);
    s.spotify.store.refuse_writes.store(false, Ordering::SeqCst);
    assert_eq!(s.list("/api/spotify/liked").await.status(), StatusCode::OK);
    assert_eq!(s.spotify.refreshes(), 1, "stored without another refresh");
    let next = instance(&s.spotify, &s.clock);
    assert_eq!(
        next.list("/api/spotify/liked").await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_refused_access_token_is_refreshed_once() {
    let s = setup();
    s.connect_web().await;
    s.spotify.refuse_below.store(2, Ordering::SeqCst);
    assert_eq!(s.list("/api/spotify/liked").await.status(), StatusCode::OK);
    s.spotify.refuse_below.store(99, Ordering::SeqCst);
    let r = s.list("/api/spotify/liked").await;
    // The grant is fine, or the refresh would have been refused: nobody is disconnected for this.
    assert_eq!(body_json(r).await["error"], "upstream");
    assert_eq!(s.spotify.refreshes(), 2);
    assert_eq!(s.status(TOKEN, &[]).await["connected"], true);
}

#[tokio::test]
async fn an_ended_connection_asks_to_reconnect_and_its_token_is_deleted() {
    let s = setup();
    s.connect_web().await;
    s.spotify.revoked.store(true, Ordering::SeqCst);
    s.clock.advance(Duration::hours(1));
    let r = s.list("/api/spotify/liked").await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    assert_eq!(body_json(r).await["error"], "reconnect");
    assert!(s.spotify.store.only().get("sealed").is_none());
    assert_eq!(s.status(TOKEN, &[]).await["connected"], false);
}

#[tokio::test]
async fn a_connection_ends_after_180_days_without_asking_spotify_or_waiting_for_the_store() {
    let s = setup();
    s.connect_web().await;
    s.clock.advance(Duration::days(180));
    // Firestore may take a day to delete it.
    assert_eq!(s.status(TOKEN, &[]).await["connected"], false);
    assert_eq!(s.spotify.refreshes(), 0);
}

#[tokio::test]
async fn spotifys_refusals_keep_their_meaning_and_are_not_retried() {
    let s = setup();
    s.connect_web().await;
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
        let r = s.list("/api/spotify/liked").await;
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
async fn disconnecting_ends_it_for_every_device_and_server() {
    let s = setup();
    s.connect_web().await;
    let other = instance(&s.spotify, &s.clock);
    assert_eq!(other.status(TOKEN, &[]).await["connected"], true);
    assert_eq!(s.disconnect().await, StatusCode::NO_CONTENT);
    let fields = s.spotify.store.only();
    assert!(fields.get("sealed").is_none(), "{fields}");
    for server in [&s, &other] {
        let r = server.list("/api/spotify/liked").await;
        assert_eq!(body_json(r).await["error"], "not_connected");
    }
    assert!(s.spotify.api_urls().is_empty());
    s.clock.advance(Duration::seconds(1));
    s.connect_web().await;
    assert_eq!(other.status(TOKEN, &[]).await["connected"], true);
}

#[tokio::test]
async fn an_old_session_is_carried_over_once() {
    let s = setup();
    let made = at(&*s.clock).timestamp();
    s.spotify.current.store(1, Ordering::SeqCst); // Spotify's side of rt-1
    let old = old_session(&s.user_key().await, made);
    s.clock.advance(Duration::days(3));

    let r = s
        .api(
            "GET",
            "/api/spotify/status",
            TOKEN,
            &[("cookie", &format!("tgd_spotify={old}"))],
            None,
        )
        .await;
    assert!(cookie_of(&r, "tgd_spotify").unwrap().contains("max-age=0"));
    let status = body_json(r).await;
    assert_eq!(
        status,
        json!({ "connected": true, "expires_at": made + 180 * 86_400 })
    );
    // Another device, with nothing.
    assert_eq!(s.list("/api/spotify/liked").await.status(), StatusCode::OK);

    // Disconnected here, a device that still has its old session does not bring the connection back.
    assert_eq!(s.disconnect().await, StatusCode::NO_CONTENT);
    let extra = [("x-spotify-session", old.as_str())];
    assert_eq!(s.status(TOKEN, &extra).await["connected"], false);
    let r = s
        .api("GET", "/api/spotify/liked", TOKEN, &extra, None)
        .await;
    assert_eq!(body_json(r).await["error"], "not_connected");
    assert!(s.spotify.store.only().get("sealed").is_none());
}

#[tokio::test]
async fn two_devices_carrying_over_at_once_make_one_connection() {
    let s = setup();
    s.spotify.current.store(1, Ordering::SeqCst);
    let old = old_session(&s.user_key().await, at(&*s.clock).timestamp());
    let extra = [("x-spotify-session", old.as_str())];
    let (a, b) = tokio::join!(s.status(TOKEN, &extra), s.status(TOKEN, &extra));
    assert_eq!(a, b);
    assert_eq!(a["connected"], true);
    assert_eq!(s.spotify.store.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_store_that_does_not_answer_never_reads_as_not_connected() {
    let s = setup();
    s.connect_web().await;
    let old = old_session(&s.user_key().await, at(&*s.clock).timestamp());
    let cookie = format!("tgd_spotify={old}");
    for broken in [&s.spotify.store.down, &s.spotify.store.no_database] {
        broken.store(true, Ordering::SeqCst);
        for (method, path) in [
            ("GET", "/api/spotify/status"),
            ("GET", "/api/spotify/liked"),
            ("POST", "/api/spotify/disconnect"),
        ] {
            let r = s
                .api(method, path, TOKEN, &[("cookie", &cookie)], None)
                .await;
            assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
            assert_eq!(cookie_of(&r, "tgd_spotify"), None, "{path}");
            assert_eq!(body_json(r).await["error"], "store_unavailable");
        }
        // A sign-in that cannot be kept says so.
        let (state, secret, link) = s.start(true).await;
        let link = format!("tgd_spotify_link={}", value_of(&link.unwrap()));
        let r = s
            .callback(&format!("code=good-code&state={state}"), Some(&link))
            .await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
        let answer = body_json(s.collect(&secret, TOKEN, true).await).await;
        assert_eq!(
            answer,
            json!({ "status": "failed", "reason": "store_unavailable" })
        );
        broken.store(false, Ordering::SeqCst);
    }
    assert_eq!(s.status(TOKEN, &[]).await["connected"], true);
}
