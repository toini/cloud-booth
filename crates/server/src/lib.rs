//! The axum server (ADR 20261220-17): the Drive and Cast stream proxies, auth (the `tgd_session`
//! cookie and device sessions), cast and remote tickets, the remote WebSocket hub, the discover and
//! crate endpoints, and static hosting of the web build. Routes and guards: `docs/specs/api.md`.

pub mod auth;
pub mod b64;
pub mod cast;
pub mod clock;
pub mod config;
pub mod crypto;
pub mod discover;
pub mod proxy;
pub mod ratelimit;
pub mod remote;
pub mod spotify;
pub mod transport;
pub mod web;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC};
use regex::Regex;
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};

use crate::auth::google::GoogleOAuth;
use crate::auth::identity::RemoteAuth;
use crate::auth::pairing::Pairings;
use crate::auth::tokens::SessionTokens;
use crate::cast::CastTickets;
use crate::clock::SharedClock;
use crate::config::Config;
use crate::discover::bandcamp_source::BandcampSource;
use crate::discover::discogs::DiscogsSource;
use crate::discover::fetcher::PoliteFetcher;
use crate::discover::soundcloud::SoundCloudSource;
use crate::ratelimit::RateLimiter;
use crate::remote::Hub;
use crate::spotify::Spotify;
use crate::transport::{SharedTransport, Transports};

/// A configuration the server refuses to start with (a test seam outside Development).
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct StartupError(pub String);

/// `Uri.EscapeDataString`'s set: everything but `A-Z a-z 0-9 - _ . ~`.
pub(crate) const URI_DATA: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// A regex from a literal pattern in this crate.
#[allow(clippy::expect_used)]
pub(crate) fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a literal pattern in this crate compiles")
}

pub struct AppState {
    pub clock: SharedClock,
    pub google: Arc<GoogleOAuth>,
    pub identity: Arc<RemoteAuth>,
    pub tokens: SessionTokens,
    pub cast: CastTickets,
    pub hub: Hub,
    pub bandcamp: BandcampSource,
    pub discogs: DiscogsSource,
    pub soundcloud: SoundCloudSource,
    pub drive: SharedTransport,
    /// Drive's `files` endpoint for the media relay; `Drive:FilesEndpoint` replaces it in Development only.
    pub drive_files_url: String,
    pub limiter: Arc<RateLimiter>,
    pub static_dir: PathBuf,
    /// Device pairings in progress (`auth::pairing`).
    pub pairings: Pairings,
    /// Spotify's sign-in and Web API; does nothing until its client is configured (ADR 20261222-46).
    pub spotify: Arc<Spotify>,
}

impl AppState {
    /// Everything the server needs, from configuration (`Section:Key`, as ASP.NET read it).
    pub fn new(
        config: &Config,
        transports: Transports,
        clock: SharedClock,
    ) -> Result<Self, StartupError> {
        let google = Arc::new(GoogleOAuth::new(config, transports.oauth.clone())?);
        let identity = Arc::new(RemoteAuth::new(config, transports.google_api.clone())?);
        let tokens = SessionTokens::new(google.clone(), identity.clone(), clock.clone());

        let seconds = |key: &str, default: f64, floor: f64| {
            Duration::from_secs_f64(config.get_or(key, default).max(floor))
        };
        let cap = |key: &str, default: u32| config.get_or(key, default).clamp(1, default);

        let bandcamp = BandcampSource::new(
            PoliteFetcher::new(
                transports.bandcamp,
                clock.clone(),
                seconds("Discover:Bandcamp:MinSpacingSeconds", 2.0, 2.0),
                cap("Discover:Bandcamp:DailyCap", 500),
            ),
            clock.clone(),
        );
        // Discogs allows 25 unauthenticated requests a minute: one per 2.6 s stays under it.
        let discogs_token = config
            .get("Discover:DiscogsToken")
            .map(str::trim)
            .filter(|t| !t.is_empty());
        let discogs = DiscogsSource::new(
            PoliteFetcher::new(
                transports.discogs,
                clock.clone(),
                seconds("Discover:Discogs:MinSpacingSeconds", 2.6, 2.6),
                cap("Discover:Discogs:DailyCap", 1000),
            )
            .with_accept("application/vnd.discogs.v2.discogs+json")
            .with_authorization(discogs_token.map(|t| format!("Discogs token={t}"))),
            clock.clone(),
        );
        let soundcloud = SoundCloudSource::new(
            PoliteFetcher::new(
                transports.soundcloud,
                clock.clone(),
                seconds("Discover:SoundCloud:MinSpacingSeconds", 2.0, 2.0),
                cap("Discover:SoundCloud:DailyCap", 300),
            )
            .with_accept("application/json"),
            clock.clone(),
        );

        let spotify = Arc::new(Spotify::new(config, transports.spotify, clock.clone())?);

        // A test seam, like GoogleOAuth:TokenEndpoint: a local fake Drive for the Android emulator run.
        // Outside Development it would send every relayed Google token somewhere else.
        let drive_files_url = config.get_nonempty("Drive:FilesEndpoint");
        if drive_files_url.is_some() && !config.is_development() {
            return Err(StartupError(
                "Drive:FilesEndpoint is a test seam and must not be set outside Development".into(),
            ));
        }

        Ok(Self {
            google,
            identity,
            tokens,
            cast: CastTickets::new(config),
            hub: Hub::default(),
            bandcamp,
            discogs,
            soundcloud,
            drive: transports.drive,
            drive_files_url: drive_files_url
                .map_or(proxy::DRIVE_FILES_URL, |u| u.trim_end_matches('/'))
                .to_owned(),
            limiter: Arc::new(RateLimiter::new(
                config.get_or("AuthSession:RateLimitPerMinute", 30),
            )),
            static_dir: PathBuf::from(config.get_nonempty("STATIC_DIR").unwrap_or("./dist")),
            pairings: Pairings::new(clock.clone()),
            spotify,
            clock,
        })
    }
}

/// Every route of `docs/specs/api.md`, then the web build with its SPA fallback.
pub fn router(state: Arc<AppState>) -> Router {
    let rate_limited = Router::new()
        .route("/api/auth/code", post(auth::endpoints::code))
        .route("/api/auth/token", post(auth::endpoints::token))
        .route("/api/auth/logout", post(auth::endpoints::logout))
        .route("/api/auth/device/code", post(auth::endpoints::device_code))
        .route(
            "/api/auth/device/logout",
            post(auth::endpoints::device_logout),
        )
        .route("/api/auth/pair/start", post(auth::endpoints::pair_start))
        .route(
            "/api/auth/pair/approve",
            post(auth::endpoints::pair_approve),
        )
        .route("/api/spotify/connect", post(spotify::endpoints::connect))
        .route("/api/spotify/callback", get(spotify::endpoints::callback))
        .route("/api/spotify/approve", post(spotify::endpoints::approve))
        .route_layer(middleware::from_fn_with_state(
            state.limiter.clone(),
            ratelimit::limit,
        ));

    let hub = Router::new()
        .route(remote::HUB_PATH, get(remote::hub))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            remote::authorize_hub,
        ));

    let static_dir = state.static_dir.clone();
    Router::new()
        .route(
            "/api/proxy/drive/{file_id}",
            get(proxy::drive).head(proxy::drive),
        )
        .route(
            "/api/proxy/cast/{file_id}",
            get(proxy::cast).head(proxy::cast),
        )
        .route("/privacy", get(privacy))
        .route("/api/auth/config", get(auth::endpoints::config))
        .route("/api/auth/pair/poll", post(auth::endpoints::pair_poll))
        .route("/pair", get(auth::endpoints::pair_page))
        .route("/api/cast/tickets", post(cast::mint))
        .route("/api/cast/tickets/renew", post(cast::renew))
        .route("/api/cast/tickets/revoke", post(cast::revoke))
        .route("/api/remote/ticket", post(remote::ticket))
        .route("/api/discover/status", get(discover::status))
        .route(
            "/api/discover/bandcamp/releases",
            get(discover::bandcamp_releases),
        )
        .route(
            "/api/discover/bandcamp/release",
            get(discover::bandcamp_release),
        )
        .route(
            "/api/discover/discogs/lookup",
            get(discover::discogs_lookup),
        )
        .route(
            "/api/discover/soundcloud/find",
            get(discover::soundcloud_find),
        )
        .route(
            "/api/proxy/discover/bandcamp/{track_id}",
            get(discover::bandcamp_audio).head(discover::bandcamp_audio),
        )
        .route("/api/spotify/config", get(spotify::endpoints::config))
        .route("/api/spotify/status", get(spotify::endpoints::status))
        .route("/api/spotify/collect", post(spotify::endpoints::collect))
        .route(
            "/api/spotify/disconnect",
            post(spotify::endpoints::disconnect),
        )
        .route("/api/spotify/playlists", get(spotify::endpoints::playlists))
        .route(
            "/api/spotify/playlists/{id}/items",
            get(spotify::endpoints::playlist_items),
        )
        .route("/api/spotify/liked", get(spotify::endpoints::liked))
        .merge(rate_limited)
        .merge(hub)
        .fallback(move |request: Request<Body>| static_files(static_dir.clone(), request))
        .with_state(state)
        .layer(middleware::from_fn(log_requests))
}

/// `GET /privacy`: the privacy policy the Play listings link to. A route of its own, so the SPA
/// fallback never answers it with `index.html`.
async fn privacy() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        include_str!("privacy.html"),
    )
        .into_response()
}

/// The web build. Files are served with their precompressed `.br`/`.gz` siblings when present; a
/// path with no file extension falls back to `index.html` with `Cache-Control: no-cache` (index.html
/// names the unfingerprinted scripts, so it must never be served from cache without revalidating).
async fn static_files(dir: PathBuf, request: Request<Body>) -> Response {
    let last_segment = request.uri().path().rsplit('/').next().unwrap_or("");
    let index = dir.join("index.html");
    let spa = !last_segment.contains('.');
    let is_index = last_segment == "index.html";
    let fingerprinted = is_fingerprinted(last_segment);
    // `/` is not a file: it takes the fallback below, as MapFallbackToFile did in Program.cs.
    let served = ServeDir::new(&dir)
        .append_index_html_on_directories(false)
        .precompressed_br()
        .precompressed_gzip()
        .oneshot(request)
        .await;
    let response = match served {
        Ok(r) => r.map(Body::new),
        Err(never) => match never {},
    };
    if response.status() != StatusCode::NOT_FOUND || !spa {
        let mut response = response;
        if response.status().is_success() {
            if is_index {
                response
                    .headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            } else if fingerprinted {
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("public, max-age=31536000, immutable"),
                );
            }
        }
        return response;
    }
    index_html(&index).await
}

/// A file dx named after its content hash (`app-dxh5de299f4adc28b82.js`): a new build gets a new name,
/// so the old one can be cached for good. The JS glue (`player.js`, `auth.js`) keeps its name across
/// builds and is revalidated as usual.
fn is_fingerprinted(file_name: &str) -> bool {
    let stem = file_name.split('.').next().unwrap_or("");
    stem.rsplit_once("-dxh").is_some_and(|(name, hash)| {
        !name.is_empty() && hash.len() >= 8 && hash.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

async fn index_html(index: &Path) -> Response {
    let request = Request::new(Body::empty());
    let mut response = match ServeFile::new(index).oneshot(request).await {
        Ok(r) => r.map(Body::new),
        Err(never) => match never {},
    };
    if response.status().is_success() {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    }
    response
}

/// Method, path and status. Never the query string: it carries cast and hub tickets.
async fn log_requests(request: Request<Body>, next: Next) -> impl IntoResponse {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let started = Instant::now();
    let response = next.run(request).await;
    tracing::info!(
        method = %method,
        path = %path,
        status = response.status().as_u16(),
        ms = started.elapsed().as_millis(),
        "request"
    );
    response
}

#[cfg(test)]
mod tests {
    use super::is_fingerprinted;

    #[test]
    fn only_dx_hashed_names_are_fingerprinted() {
        assert!(is_fingerprinted("app-dxh5de299f4adc28b82.js"));
        assert!(is_fingerprinted("app_bg-dxh579c605bba3d2ce1.wasm"));
        assert!(is_fingerprinted("main-dxh0123abcd.css"));
        assert!(!is_fingerprinted("player.js"));
        assert!(!is_fingerprinted("index.html"));
        assert!(!is_fingerprinted("-dxh5de299f4adc28b82.js"));
        assert!(!is_fingerprinted("app-dxhnothex1234.js"));
        assert!(!is_fingerprinted("app-dxh12.js"));
    }
}
