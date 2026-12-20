//! Shared by the integration tests: Google, Drive and the stores answered in process (`FakeGoogle.cs`,
//! the `Recorded` handlers), the recorded fixtures, and a host built the way `main` builds it.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use chrono::{DateTime, TimeZone, Utc};
use server::clock::{Clock, ManualClock, SystemClock};
use server::config::Config;
use server::transport::{
    BoxFuture, OutRequest, OutResponse, SharedTransport, Transport, TransportError, Transports,
};
use server::{AppState, router};
use tokio::sync::Semaphore;
use tower::ServiceExt;

pub const CLIENT_SECRET: &str = "fake-client-secret";
pub const COOKIE_SECRET: &str = "a-cookie-secret-that-is-at-least-32-characters";
pub const FAKE_USERS: &str =
    "fixture-access-token=toni;renewed-access-token=toni;other-user-token=mallory";
pub const WEB_CLIENT: &str = server::auth::identity::DEFAULT_GOOGLE_CLIENT_ID;
pub const ANDROID_CLIENT: &str = "android-client.apps.googleusercontent.com";
pub const ANDROID_REDIRECT: &str = "com.example.tgd:/oauth2redirect";

#[derive(Debug, Clone)]
pub struct Call {
    pub host: String,
    pub path: String,
    pub form: HashMap<String, String>,
    pub authorization: Option<String>,
}

/// Google's token and revoke endpoints, and Drive's media endpoint. Codes are `code-{user}`;
/// `code-noref` answers without a refresh token. Access tokens alternate between the two
/// `FAKE_USERS` maps to "toni". A code with a `code_verifier` is a native (Android) PKCE code.
#[derive(Default)]
pub struct FakeGoogle {
    pub calls: Mutex<Vec<Call>>,
    pub revoked: Mutex<HashSet<String>>,
    pub expires_in: AtomicI64,
    pub down: AtomicBool,
    /// Held while set, to make concurrent refreshes overlap.
    pub gate: Mutex<Option<Arc<Semaphore>>>,
    issued: AtomicU32,
}

impl FakeGoogle {
    pub fn new() -> Arc<Self> {
        let fake = Self::default();
        fake.expires_in.store(3600, Ordering::SeqCst);
        Arc::new(fake)
    }

    pub fn revoke(&self, token: &str) {
        self.revoked.lock().unwrap().insert(token.to_owned());
    }

    pub fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    pub fn count(&self, grant_type: &str) -> usize {
        self.calls()
            .iter()
            .filter(|c| {
                c.path == "/token"
                    && c.form.get("grant_type").map(String::as_str) == Some(grant_type)
            })
            .count()
    }

    pub fn revoke_calls(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|c| c.path == "/revoke")
            .map(|c| c.form["token"].clone())
            .collect()
    }

    pub fn drive_authorizations(&self) -> Vec<Option<String>> {
        self.calls()
            .into_iter()
            .filter(|c| c.path.starts_with("/drive/"))
            .map(|c| c.authorization)
            .collect()
    }

    fn next_access_token(&self) -> &'static str {
        if self.issued.fetch_add(1, Ordering::SeqCst).is_multiple_of(2) {
            "fixture-access-token"
        } else {
            "renewed-access-token"
        }
    }

    fn json(status: StatusCode, value: serde_json::Value) -> OutResponse {
        OutResponse::new(status, value.to_string())
    }

    fn ok(&self, access: &str, refresh: Option<&str>) -> OutResponse {
        let mut body = serde_json::json!({
            "access_token": access,
            "expires_in": self.expires_in.load(Ordering::SeqCst),
            "token_type": "Bearer",
        });
        if let Some(r) = refresh {
            body["refresh_token"] = r.into();
        }
        Self::json(StatusCode::OK, body)
    }

    fn error(error: &str) -> OutResponse {
        Self::json(
            StatusCode::BAD_REQUEST,
            serde_json::json!({ "error": error, "error_description": "fake" }),
        )
    }

    async fn answer(&self, request: OutRequest) -> OutResponse {
        let url = url::Url::parse(&request.url).unwrap();
        let host = url.host_str().unwrap_or("").to_owned();
        let form: HashMap<String, String> = request.form_fields().into_iter().collect();
        self.calls.lock().unwrap().push(Call {
            host: host.clone(),
            path: url.path().to_owned(),
            form: form.clone(),
            authorization: request
                .headers
                .get(http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
        });

        if host == "www.googleapis.com" && url.path().starts_with("/drive/") {
            return OutResponse::new(StatusCode::OK, "audio");
        }
        if host != "oauth2.googleapis.com" {
            return OutResponse::new(StatusCode::NOT_FOUND, "");
        }
        let gate = self.gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            drop(gate.acquire().await);
        }
        if self.down.load(Ordering::SeqCst) {
            return Self::json(
                StatusCode::SERVICE_UNAVAILABLE,
                serde_json::json!({ "error": "backend" }),
            );
        }
        let field = |k: &str| form.get(k).map(String::as_str).unwrap_or("");

        if url.path() == "/revoke" {
            self.revoke(field("token"));
            return Self::json(StatusCode::OK, serde_json::json!({}));
        }
        // An Android client has no secret; the web client must send its own.
        let android = field("client_id") == ANDROID_CLIENT;
        if !android && field("client_secret") != CLIENT_SECRET {
            return Self::json(
                StatusCode::UNAUTHORIZED,
                serde_json::json!({ "error": "invalid_client" }),
            );
        }
        if android && form.contains_key("client_secret") {
            return Self::json(
                StatusCode::UNAUTHORIZED,
                serde_json::json!({ "error": "invalid_client" }),
            );
        }
        match field("grant_type") {
            "authorization_code" if android => {
                if field("redirect_uri") != ANDROID_REDIRECT || field("code_verifier").len() < 43 {
                    return Self::error("invalid_grant");
                }
                match field("code") {
                    "code-toni" => self.ok("fixture-access-token", Some("rt-device-toni")),
                    "code-mallory" => self.ok("other-user-token", Some("rt-device-mallory")),
                    "code-noref" => self.ok("fixture-access-token", None),
                    _ => Self::error("invalid_grant"),
                }
            }
            // An Android Authorization API server auth code, redeemed by the web client: empty
            // redirect_uri, no verifier. Its codes start with `sac-`.
            "authorization_code" if field("code").starts_with("sac-") => {
                if !form.contains_key("redirect_uri")
                    || !field("redirect_uri").is_empty()
                    || form.contains_key("code_verifier")
                {
                    return Self::error("invalid_grant");
                }
                match field("code") {
                    "sac-toni" => self.ok("fixture-access-token", Some("rt-app-toni")),
                    "sac-mallory" => self.ok("other-user-token", Some("rt-app-mallory")),
                    _ => Self::error("invalid_grant"),
                }
            }
            "authorization_code" => {
                if field("redirect_uri") != "postmessage" {
                    return Self::error("redirect_uri_mismatch");
                }
                match field("code") {
                    "code-toni" => self.ok("fixture-access-token", Some("rt-toni")),
                    "code-mallory" => self.ok("other-user-token", Some("rt-mallory")),
                    "code-noref" => self.ok("fixture-access-token", None),
                    _ => Self::error("invalid_grant"),
                }
            }
            "refresh_token" => {
                let rt = field("refresh_token");
                if self.revoked.lock().unwrap().contains(rt) || !rt.starts_with("rt-") {
                    Self::error("invalid_grant")
                } else {
                    let token = self.next_access_token();
                    self.ok(token, None)
                }
            }
            _ => Self::error("unsupported_grant_type"),
        }
    }
}

impl Transport for FakeGoogle {
    fn send(&self, request: OutRequest) -> BoxFuture<'_, Result<OutResponse, TransportError>> {
        Box::pin(async move { Ok(self.answer(request).await) })
    }
}

/// A store answered from recorded pages, keyed by the full URL; every request is logged.
pub struct Recorded {
    pages: HashMap<String, String>,
    pub fetched: Mutex<Vec<OutRequest>>,
}

impl Recorded {
    pub fn new(pages: &[(String, String)]) -> Arc<Self> {
        Arc::new(Self {
            pages: pages.iter().cloned().collect(),
            fetched: Mutex::new(Vec::new()),
        })
    }

    pub fn count(&self) -> usize {
        self.fetched.lock().unwrap().len()
    }

    pub fn urls(&self) -> Vec<String> {
        self.fetched
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.url.clone())
            .collect()
    }
}

impl Transport for Recorded {
    fn send(&self, request: OutRequest) -> BoxFuture<'_, Result<OutResponse, TransportError>> {
        Box::pin(async move {
            let body = self.pages.get(&request.url).cloned();
            self.fetched.lock().unwrap().push(request);
            Ok(match body {
                Some(b) => OutResponse::new(StatusCode::OK, b),
                None => OutResponse::new(StatusCode::NOT_FOUND, ""),
            })
        })
    }
}

/// A recorded page from `tests/fixtures/discover/{source}/{name}`.
pub fn fixture(source: &str, name: &str) -> String {
    let path = format!(
        "{}/../../tests/fixtures/discover/{source}/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The code flow on, the fake users mapped, "toni" allowlisted.
pub fn on(per_minute: u32) -> Vec<(String, String)> {
    vec![
        ("GoogleOAuth:ClientSecret".into(), CLIENT_SECRET.into()),
        ("AuthSession:CookieSecret".into(), COOKIE_SECRET.into()),
        (
            "AuthSession:RateLimitPerMinute".into(),
            per_minute.to_string(),
        ),
        ("RemoteAuth:FakeUsers".into(), FAKE_USERS.into()),
        ("RemoteAuth:AllowedUsers".into(), "toni".into()),
        (
            "RemoteAuth:GoogleClientIds".into(),
            format!("{WEB_CLIENT},{ANDROID_CLIENT}"),
        ),
    ]
}

pub fn config(settings: &[(String, String)]) -> Config {
    let mut config = Config::from_pairs(settings.iter().map(|(k, v)| (k.as_str(), v.clone())));
    if config.get("ASPNETCORE_ENVIRONMENT").is_none() {
        config.set("ASPNETCORE_ENVIRONMENT", "Development");
    }
    config
}

pub struct Host {
    pub app: Router,
    pub google: Arc<FakeGoogle>,
    pub state: Arc<AppState>,
}

/// A Development host with every outbound call answered by `FakeGoogle`.
pub fn host(settings: &[(String, String)]) -> Host {
    host_with(settings, |_| {})
}

/// The same, with a chance to replace parts of the state (the store sources) before it starts.
pub fn host_with(settings: &[(String, String)], adjust: impl FnOnce(&mut AppState)) -> Host {
    let google = FakeGoogle::new();
    let transport: SharedTransport = google.clone();
    let mut state = AppState::new(
        &config(settings),
        Transports::all(transport),
        Arc::new(SystemClock),
    )
    .unwrap();
    adjust(&mut state);
    let state = Arc::new(state);
    Host {
        app: router(state.clone()),
        google,
        state,
    }
}

impl Host {
    pub async fn send(&self, request: Request<Body>) -> Response<Body> {
        self.app.clone().oneshot(request).await.unwrap()
    }
}

pub async fn body_string(response: Response<Body>) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

pub async fn body_json(response: Response<Body>) -> serde_json::Value {
    serde_json::from_str(&body_string(response).await).unwrap()
}

/// `Set-Cookie` for the session cookie, if any.
pub fn set_cookie(response: &Response<Body>) -> Option<String> {
    response
        .headers()
        .get_all(http::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with("tgd_session="))
        .map(str::to_owned)
}

pub fn session_value(response: &Response<Body>) -> Option<String> {
    set_cookie(response).map(|h| h.split(';').next().unwrap()["tgd_session=".len()..].to_owned())
}

pub fn get(path: &str) -> http::request::Builder {
    Request::builder()
        .method("GET")
        .uri(path)
        .header("host", "localhost")
}

pub fn post(path: &str) -> http::request::Builder {
    Request::builder()
        .method("POST")
        .uri(path)
        .header("host", "localhost")
}

/// A clock the test moves by hand, starting at `y-m-d h:00 UTC`.
pub fn manual_clock(y: i32, m: u32, d: u32, h: u32) -> Arc<ManualClock> {
    ManualClock::new(Utc.with_ymd_and_hms(y, m, d, h, 0, 0).unwrap())
}

pub fn at(clock: &dyn Clock) -> DateTime<Utc> {
    clock.now()
}

/// A store that answers with a function of the request; every request is logged.
pub struct Store {
    answer: Box<dyn Fn(&OutRequest) -> OutResponse + Send + Sync>,
    pub requests: Mutex<Vec<OutRequest>>,
}

impl Store {
    pub fn new(answer: impl Fn(&OutRequest) -> OutResponse + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            answer: Box::new(answer),
            requests: Mutex::new(Vec::new()),
        })
    }

    pub fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    pub fn urls(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.url.clone())
            .collect()
    }
}

impl Transport for Store {
    fn send(&self, request: OutRequest) -> BoxFuture<'_, Result<OutResponse, TransportError>> {
        Box::pin(async move {
            let response = (self.answer)(&request);
            self.requests.lock().unwrap().push(request);
            Ok(response)
        })
    }
}

pub type Waits = Arc<Mutex<Vec<std::time::Duration>>>;

/// A `PoliteFetcher` delay that records each wait and moves the clock instead of sleeping.
pub fn recording_delay(clock: Arc<ManualClock>) -> (server::discover::fetcher::Delay, Waits) {
    let waits: Waits = Arc::new(Mutex::new(Vec::new()));
    let log = waits.clone();
    let delay: server::discover::fetcher::Delay = Arc::new(move |wait| {
        log.lock().unwrap().push(wait);
        clock.advance(chrono::Duration::from_std(wait).unwrap());
        Box::pin(async {})
    });
    (delay, waits)
}

/// A fetcher on `transport` with the given spacing and cap, waiting on `clock` instead of sleeping.
pub fn polite(
    transport: SharedTransport,
    clock: Arc<ManualClock>,
    spacing_seconds: f64,
    cap: u32,
) -> (server::discover::fetcher::PoliteFetcher, Waits) {
    let (delay, waits) = recording_delay(clock.clone());
    let fetcher = server::discover::fetcher::PoliteFetcher::new(
        transport,
        clock,
        std::time::Duration::from_secs_f64(spacing_seconds),
        cap,
    )
    .with_delay(delay);
    (fetcher, waits)
}
