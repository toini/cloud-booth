//! `/api/spotify/*` (ADR 20261222-46; routes and guards: `docs/specs/api.md`).
//!
//! Every route but `config`, `callback` and `approve` needs a Bearer Google token of an allowed account, and
//! that verified account alone says whose Spotify connection is used. Until 2026-12-26 each browser held its own
//! in the `tgd_spotify` cookie and the Android app in `X-Spotify-Session`: one that still comes is carried over.
//!
//! Spotify's refusals answer `409` (`not_connected`, `reconnect`) or carry an `error` code, never a bare
//! `401`: the app takes that for an ended Google sign-in.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::Response;
use bytes::Bytes;
use serde_json::{Value, json};
use tgd_core::spotify::{self as model, Status};

use super::links::Collected;
use super::{Connection, SpotifyError, links};
use crate::AppState;
use crate::auth::endpoints::{html_escape, html_page};
use crate::auth::identity::UserIdentity;
use crate::crypto::fixed_time_eq;
use crate::web::{self, is_same_origin, no_store, request_host};

pub const COOKIE_NAME: &str = "tgd_spotify";
/// The browser that started a sign-in. Lax: Spotify's redirect back is a cross-site navigation.
pub const LINK_COOKIE: &str = "tgd_spotify_link";
pub const SESSION_HEADER: &str = "x-spotify-session";
const COOKIE_PATH: &str = "/api/spotify";
/// Spotify's most per page: 50 playlists or liked tracks, 100 playlist entries.
const PAGE: u32 = 50;
const ITEMS_PAGE: u32 = 100;
const MAX_OFFSET: i64 = 100_000;

async fn identify(state: &AppState, headers: &HeaderMap) -> Result<UserIdentity, Response> {
    let token = web::authorization(headers, "Bearer", true)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| no_store(web::empty(StatusCode::UNAUTHORIZED)))?;
    state
        .identity
        .identify(token)
        .await
        .ok_or_else(|| no_store(web::error(StatusCode::FORBIDDEN, "not_allowed")))
}

/// A browser names its origin on every POST, and it must be ours; the Android app sends none.
fn foreign_origin(headers: &HeaderMap, uri: &Uri) -> bool {
    headers.contains_key(header::ORIGIN) && !is_same_origin(headers, &request_host(headers, uri))
}

fn unavailable() -> Response {
    no_store(web::error(
        StatusCode::SERVICE_UNAVAILABLE,
        "spotify_unavailable",
    ))
}

fn add_cookie(response: &mut Response, cookie: &str) {
    if let Ok(v) = HeaderValue::from_str(cookie) {
        response.headers_mut().append(header::SET_COOKIE, v);
    }
}

fn deleted(name: &str) -> String {
    format!(
        "{name}=; expires=Thu, 01 Jan 1970 00:00:00 GMT; max-age=0; path={COOKIE_PATH}; secure; samesite=strict; httponly"
    )
}

/// The Spotify connection of the caller's Google account.
async fn connection(
    state: &AppState,
    headers: &HeaderMap,
    user: &UserIdentity,
) -> Result<Option<Connection>, SpotifyError> {
    let carried = headers
        .get(SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .or_else(|| web::cookie(headers, COOKIE_NAME))
        .and_then(|raw| state.spotify.device_session(&raw, &user.user_key));
    state
        .spotify
        .connection(&user.user_key, carried.as_ref())
        .await
}

/// Deletes a browser's old session cookie: the store has the answer now.
fn drop_old_cookie(headers: &HeaderMap, mut response: Response) -> Response {
    if web::has_cookie(headers, COOKIE_NAME) {
        add_cookie(&mut response, &deleted(COOKIE_NAME));
    }
    response
}

/// `GET /api/spotify/config`: whether the server has a Spotify client. No secret, no lookup.
pub async fn config(State(state): State<Arc<AppState>>) -> Response {
    no_store(web::json(
        StatusCode::OK,
        &json!({ "available": state.spotify.is_available() }),
    ))
}

/// `GET /api/spotify/status`: whether this Google account has a Spotify account connected.
pub async fn status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let user = match identify(&state, &headers).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !state.spotify.is_available() {
        return unavailable();
    }
    match connection(&state, &headers, &user).await {
        Ok(connection) => drop_old_cookie(
            &headers,
            no_store(web::json_ok(&Status {
                connected: connection.is_some(),
                expires_at: connection.map(|c| c.expires_at()),
            })),
        ),
        Err(e) => refused(&e),
    }
}

/// `POST /api/spotify/connect`: starts a sign-in. `{authorize_url, poll_secret, code, expires_in, interval}`.
pub async fn connect(State(state): State<Arc<AppState>>, headers: HeaderMap, uri: Uri) -> Response {
    if foreign_origin(&headers, &uri) {
        return no_store(web::empty(StatusCode::FORBIDDEN));
    }
    let user = match identify(&state, &headers).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !state.spotify.is_available() {
        return unavailable();
    }
    let Some(started) = state.spotify.links.start(&user.user_key) else {
        return no_store(web::error(StatusCode::SERVICE_UNAVAILABLE, "busy"));
    };
    let Some(url) = state.spotify.authorize_url(&started.state) else {
        return unavailable();
    };
    let mut response = no_store(web::json(
        StatusCode::OK,
        &json!({
            "authorize_url": url,
            "poll_secret": started.poll_secret,
            "code": started.code,
            "expires_in": links::TTL_SECONDS,
            "interval": 2,
        }),
    ));
    if headers.contains_key(header::ORIGIN) {
        add_cookie(
            &mut response,
            &format!(
                "{LINK_COOKIE}={}; max-age={}; path={COOKIE_PATH}; secure; samesite=lax; httponly",
                started.state,
                links::TTL_SECONDS
            ),
        );
    }
    response
}

fn page(status: StatusCode, heading: &str, text: &str) -> Response {
    html_page(
        status,
        "Connect Spotify",
        &format!("<h1>{heading}</h1><p>{text}</p>"),
    )
}

/// `GET /api/spotify/callback?code|error&state`: Spotify's redirect back, as an HTML page.
///
/// In the browser that started the sign-in the code is exchanged at once. Anywhere else (the Android app
/// opened the system's browser) the person first compares a number with the one the app shows, so a link someone
/// else made cannot collect this person's Spotify account unnoticed.
pub async fn callback(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if !state.spotify.is_available() {
        return page(
            StatusCode::NOT_FOUND,
            "Not available",
            "Spotify is not set up here.",
        );
    }
    let link = web::query_param(&uri, "state").unwrap_or_default();
    if web::query_param(&uri, "error").is_some() {
        state.spotify.links.fail(&link, "denied");
        return page(
            StatusCode::OK,
            "Not connected",
            "Spotify was not connected. You can close this tab and go back to Cloud Booth.",
        );
    }
    let code = web::query_param(&uri, "code").unwrap_or_default();
    if code.is_empty() || code.len() > 4096 {
        return expired_page();
    }
    let same_browser = web::cookie(&headers, LINK_COOKIE)
        .is_some_and(|c| fixed_time_eq(c.as_bytes(), link.as_bytes()));
    if same_browser {
        return match state.spotify.links.take(&link) {
            Some(user) => finish(&state, &link, &user, &code).await,
            None => expired_page(),
        };
    }
    match state.spotify.links.hold(&link, &code) {
        Some(match_code) => html_page(
            StatusCode::OK,
            "Connect Spotify",
            &format!(
                r#"<h1>Connect Spotify?</h1>
<p>Cloud Booth gets to read your Spotify playlists and liked tracks.</p>
<p>Only continue if you started this just now and Cloud Booth shows this number:</p>
<p style="font-size:2rem;font-weight:700">{}</p>
<form method="post" action="/api/spotify/approve"><input type="hidden" name="state" value="{}">
<button type="submit" style="margin:0">Connect</button></form>"#,
                html_escape(&match_code),
                html_escape(&link)
            ),
        ),
        None => expired_page(),
    }
}

fn expired_page() -> Response {
    page(
        StatusCode::BAD_REQUEST,
        "Start again",
        "This sign-in is already used or older than ten minutes. Start it again in Cloud Booth.",
    )
}

/// `POST /api/spotify/approve` (an HTML form): the confirmation from [`callback`]'s page.
pub async fn approve(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    if !is_same_origin(&headers, &request_host(&headers, &uri)) {
        return no_store(web::empty(StatusCode::FORBIDDEN));
    }
    let link = form_urlencoded::parse(&body)
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default();
    match state.spotify.links.confirm(&link) {
        Some((user, code)) => finish(&state, &link, &user, &code).await,
        None => expired_page(),
    }
}

async fn finish(state: &AppState, link: &str, user: &str, code: &str) -> Response {
    let mut response = match state.spotify.connect(user, code).await {
        Ok(()) => {
            state.spotify.links.connected(link);
            page(
                StatusCode::OK,
                "Connected",
                "Spotify is connected. You can close this tab and go back to Cloud Booth.",
            )
        }
        Err(SpotifyError::Store) => {
            state.spotify.links.fail(link, "store_unavailable");
            page(
                StatusCode::SERVICE_UNAVAILABLE,
                "Not connected",
                "Cloud Booth could not save the connection. Start it again in a minute.",
            )
        }
        Err(_) => {
            state.spotify.links.fail(link, "exchange_failed");
            page(
                StatusCode::BAD_GATEWAY,
                "Not connected",
                "Spotify did not accept the sign-in. Start it again in Cloud Booth.",
            )
        }
    };
    add_cookie(&mut response, &deleted(LINK_COOKIE));
    response
}

/// `POST /api/spotify/collect` `{poll_secret}`: `{status: "pending"}`, once `{status: "connected"}`, or
/// `{status: "failed", reason}`.
pub async fn collect(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    if foreign_origin(&headers, &uri) {
        return no_store(web::empty(StatusCode::FORBIDDEN));
    }
    let user = match identify(&state, &headers).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let body = match web::read_json_body(&headers, &body, true) {
        Ok(b) => b,
        Err(s) => return no_store(web::empty(s)),
    };
    if !state.spotify.is_available() {
        return unavailable();
    }
    let secret = match web::str_field(body.as_ref(), "poll_secret") {
        Ok(Some(s)) if !s.is_empty() && s.len() <= 128 => s,
        _ => return no_store(web::error(StatusCode::BAD_REQUEST, "invalid_request")),
    };
    let answer = |v: &Value| no_store(web::json(StatusCode::OK, v));
    match state.spotify.links.collect(secret, &user.user_key) {
        Collected::Pending => answer(&json!({ "status": "pending" })),
        Collected::Expired => answer(&json!({ "status": "failed", "reason": "expired" })),
        Collected::Failed(reason) => answer(&json!({ "status": "failed", "reason": reason })),
        Collected::Connected => {
            drop_old_cookie(&headers, answer(&json!({ "status": "connected" })))
        }
    }
}

/// `POST /api/spotify/disconnect`: ends the connection for every browser and device of this Google account.
/// Spotify has no endpoint that revokes a grant; the page links to the account's own list of apps.
pub async fn disconnect(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if foreign_origin(&headers, &uri) {
        return no_store(web::empty(StatusCode::FORBIDDEN));
    }
    let user = match identify(&state, &headers).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    if !state.spotify.is_available() {
        return unavailable();
    }
    match state.spotify.disconnect(&user.user_key).await {
        Ok(()) => drop_old_cookie(&headers, no_store(web::empty(StatusCode::NO_CONTENT))),
        Err(e) => refused(&e),
    }
}

/// `GET /api/spotify/playlists?offset`.
pub async fn playlists(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    list(
        &state,
        &headers,
        &uri,
        |offset| format!("/me/playlists?limit={PAGE}&offset={offset}"),
        model::playlists,
    )
    .await
}

/// `POST /api/spotify/playlist?offset` `{id}`. The id is in the body because request logs, Cloud Run's own
/// included, keep every URL, and Spotify data stays out of logs.
pub async fn playlist_items(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    if foreign_origin(&headers, &uri) {
        return no_store(web::empty(StatusCode::FORBIDDEN));
    }
    let body = match web::read_json_body(&headers, &body, true) {
        Ok(b) => b,
        Err(s) => return no_store(web::empty(s)),
    };
    let id = match web::str_field(body.as_ref(), "id") {
        Ok(Some(id)) if model::is_id(id) => id,
        _ => return no_store(web::error(StatusCode::BAD_REQUEST, "invalid_request")),
    };
    list(
        &state,
        &headers,
        &uri,
        |offset| format!("/playlists/{id}/items?limit={ITEMS_PAGE}&offset={offset}"),
        model::tracks,
    )
    .await
}

/// `GET /api/spotify/liked?offset`.
pub async fn liked(State(state): State<Arc<AppState>>, headers: HeaderMap, uri: Uri) -> Response {
    list(
        &state,
        &headers,
        &uri,
        |offset| format!("/me/tracks?limit={PAGE}&offset={offset}"),
        model::tracks,
    )
    .await
}

/// One page of a list: `{page}`.
async fn list<T: serde::Serialize>(
    state: &AppState,
    headers: &HeaderMap,
    uri: &Uri,
    path: impl Fn(u32) -> String,
    read: impl Fn(&Value, u32) -> Option<model::Page<T>>,
) -> Response {
    let user = match identify(state, headers).await {
        Ok(u) => u,
        Err(r) => return r,
    };
    let offset = match web::query_i64(uri, "offset").map(Option::unwrap_or_default) {
        Ok(o) if (0..=MAX_OFFSET).contains(&o) => u32::try_from(o).unwrap_or(0),
        _ => return no_store(web::error(StatusCode::BAD_REQUEST, "invalid_request")),
    };
    if !state.spotify.is_available() {
        return unavailable();
    }
    let connection = match connection(state, headers, &user).await {
        Ok(Some(c)) => c,
        Ok(None) => return drop_old_cookie(headers, refused(&SpotifyError::NotConnected)),
        Err(e) => return refused(&e),
    };
    let answer = state
        .spotify
        .get(&user.user_key, &connection, &path(offset))
        .await;
    let response = match answer.map(|body| read(&body, offset)) {
        Ok(Some(page)) => no_store(web::json(StatusCode::OK, &json!({ "page": page }))),
        Ok(None) => {
            tracing::warn!("Spotify's answer was not a page");
            refused(&SpotifyError::Upstream)
        }
        Err(e) => refused(&e),
    };
    drop_old_cookie(headers, response)
}

fn refused(error: &SpotifyError) -> Response {
    let (status, code) = match error {
        SpotifyError::NotConnected => (StatusCode::CONFLICT, "not_connected"),
        SpotifyError::Reconnect => (StatusCode::CONFLICT, "reconnect"),
        SpotifyError::Store => (StatusCode::SERVICE_UNAVAILABLE, "store_unavailable"),
        SpotifyError::Forbidden => (StatusCode::FORBIDDEN, "spotify_forbidden"),
        SpotifyError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
        SpotifyError::Quota => (StatusCode::TOO_MANY_REQUESTS, "quota"),
        SpotifyError::RateLimited(_) => (StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
        SpotifyError::Upstream => (StatusCode::BAD_GATEWAY, "upstream"),
    };
    let mut body = json!({ "error": code });
    if let SpotifyError::RateLimited(Some(seconds)) = error {
        body["retry_after"] = (*seconds).into();
    }
    no_store(web::json(status, &body))
}
