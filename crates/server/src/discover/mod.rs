//! Track discovery's server side (`DiscoverEndpoints.cs`, `CrateEndpoints.cs`, ADR 20261025-54). The
//! browser cannot read store pages (no CORS), so the server fetches them, politely, for the one
//! allowlisted user, and only as the answer to something Toni did.

pub mod bandcamp_parser;
pub mod bandcamp_source;
pub mod bandcamp_urls;
pub mod discogs;
pub mod fetcher;
pub mod soundcloud;

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::json;

use self::bandcamp_parser::Release;
use self::fetcher::FetchError;
use crate::AppState;
use crate::config::utf16_len;
use crate::web::{self, is_same_site_or_direct, request_host};

/// Under /api/proxy/ so the browser sends the `drive_token` cookie with a media request.
pub const AUDIO_PATH: &str = "/api/proxy/discover/bandcamp/";

/// The allowlisted user only. Without this the service would be an open proxy fetching stores under our IPs.
async fn authorize(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    let token = web::authorization(headers, "Bearer", true).filter(|t| !t.is_empty());
    let Some(token) = token else {
        return Some(web::empty(StatusCode::UNAUTHORIZED));
    };
    if state.identity.identify(token).await.is_none() {
        return Some(web::empty(StatusCode::FORBIDDEN));
    }
    None
}

macro_rules! bind {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(status) => return web::empty(status),
        }
    };
}

/// `GET /api/discover/status`.
pub async fn status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(refused) = authorize(&state, &headers).await {
        return refused;
    }
    let f = &state.bandcamp.fetcher;
    web::json(
        StatusCode::OK,
        &json!({ "bandcamp": { "usedToday": f.used_today(), "dailyCap": f.daily_cap } }),
    )
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseRefDto<'a> {
    url: &'a str,
    #[serde(rename = "type")]
    kind: &'a str,
    id: Option<i64>,
    title: &'a str,
    artist: Option<&'a str>,
}

/// `GET /api/discover/bandcamp/releases?url&refresh`.
pub async fn bandcamp_releases(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let refresh = bind!(web::query_bool(&uri, "refresh"));
    if let Some(refused) = authorize(&state, &headers).await {
        return refused;
    }
    let Some(page) = bandcamp_urls::music_page(web::query_param(&uri, "url").as_deref()) else {
        return web::error(
            StatusCode::BAD_REQUEST,
            "Not a Bandcamp label or artist URL",
        );
    };
    match state
        .bandcamp
        .list_releases(&page, refresh == Some(true))
        .await
    {
        Ok(items) => {
            let releases: Vec<ReleaseRefDto> = items
                .iter()
                .map(|i| ReleaseRefDto {
                    url: &i.url,
                    kind: &i.kind,
                    id: i.id,
                    title: &i.title,
                    artist: i.artist.as_deref(),
                })
                .collect();
            web::json_ok(&json!({ "source": "bandcamp", "page": page, "releases": releases }))
        }
        Err(e) => bandcamp_error(&e),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TrackDto<'a> {
    track_id: i64,
    number: Option<i32>,
    title: &'a str,
    artist: &'a str,
    duration: f64,
    track_url: Option<&'a str>,
    isrc: Option<&'a str>,
    playable: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseDto<'a> {
    source: &'static str,
    url: &'a str,
    #[serde(rename = "type")]
    kind: &'a str,
    id: i64,
    title: &'a str,
    artist: &'a str,
    label: Option<&'a str>,
    label_url: Option<&'a str>,
    /// As System.Text.Json wrote a `DateTimeOffset`: `2025-11-09T18:21:12+00:00`.
    release_date: Option<String>,
    tags: &'a [String],
    tracks: Vec<TrackDto<'a>>,
    album_url: Option<&'a str>,
    streaming_limit: Option<i32>,
}

fn offset_date(d: DateTime<Utc>) -> String {
    d.format("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

fn release_dto(r: &Release) -> ReleaseDto<'_> {
    ReleaseDto {
        source: "bandcamp",
        url: &r.url,
        kind: &r.kind,
        id: r.id,
        title: &r.title,
        artist: &r.artist,
        label: r.label.as_deref(),
        label_url: r.label_url.as_deref(),
        release_date: r.release_date.map(offset_date),
        tags: &r.tags,
        // Stream URLs never leave the server: only whether a track is playable.
        tracks: r
            .tracks
            .iter()
            .map(|t| TrackDto {
                track_id: t.track_id,
                number: t.number,
                title: &t.title,
                artist: &t.artist,
                duration: t.duration,
                track_url: t.track_url.as_deref(),
                isrc: t.isrc.as_deref(),
                playable: t.stream_url.is_some(),
            })
            .collect(),
        album_url: r.album_url.as_deref(),
        streaming_limit: r.streaming_limit,
    }
}

/// `GET /api/discover/bandcamp/release?url`.
pub async fn bandcamp_release(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if let Some(refused) = authorize(&state, &headers).await {
        return refused;
    }
    let Some(page) = bandcamp_urls::release_page(web::query_param(&uri, "url").as_deref()) else {
        return web::error(StatusCode::BAD_REQUEST, "Not a Bandcamp album or track URL");
    };
    match state.bandcamp.get_release(&page, false).await {
        Ok(Some(release)) => web::json_ok(&release_dto(&release)),
        Ok(None) => web::error(StatusCode::NOT_FOUND, "No release data on that page"),
        Err(e) => bandcamp_error(&e),
    }
}

fn bandcamp_error(e: &FetchError) -> Response {
    match e {
        FetchError::Cap(message) => web::error(StatusCode::TOO_MANY_REQUESTS, message),
        FetchError::Failed { status: 404, .. } => {
            web::error(StatusCode::NOT_FOUND, "Bandcamp has no such page")
        }
        FetchError::Failed { message, .. } => web::error(StatusCode::BAD_GATEWAY, message),
        FetchError::Transport(_) | FetchError::Unreadable => {
            web::error(StatusCode::BAD_GATEWAY, "Bandcamp did not answer")
        }
        FetchError::Timeout => web::error(StatusCode::GATEWAY_TIMEOUT, "Bandcamp timed out"),
    }
}

fn crate_error(store: &str, e: &FetchError) -> Response {
    match e {
        FetchError::Cap(message) => web::error(StatusCode::TOO_MANY_REQUESTS, message),
        FetchError::Failed { status: 429, .. } => web::error(
            StatusCode::TOO_MANY_REQUESTS,
            &format!("{store} asked us to slow down"),
        ),
        FetchError::Failed { message, .. } => web::error(StatusCode::BAD_GATEWAY, message),
        FetchError::Transport(_) => {
            web::error(StatusCode::BAD_GATEWAY, &format!("{store} did not answer"))
        }
        FetchError::Timeout => {
            web::error(StatusCode::GATEWAY_TIMEOUT, &format!("{store} timed out"))
        }
        FetchError::Unreadable => web::error(
            StatusCode::BAD_GATEWAY,
            &format!("{store} sent something unreadable"),
        ),
    }
}

/// `GET|HEAD /api/proxy/discover/bandcamp/{trackId}?release&probe`: a 302 to Bandcamp's stream CDN
/// (bytes never pass through here), or with `probe=1` the status a media element would hide. An app has
/// no cookie: it sends the token as `Bearer`, and gets the address as `{"url"}` to read from itself.
pub async fn bandcamp_audio(
    State(state): State<Arc<AppState>>,
    Path(track_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    // The {trackId:long} route constraint: anything else is not this route.
    let Ok(track_id) = track_id.parse::<i64>() else {
        return web::empty(StatusCode::NOT_FOUND);
    };
    if !is_same_site_or_direct(&headers, &request_host(&headers, &uri)) {
        return web::empty(StatusCode::FORBIDDEN);
    }
    let bearer = web::authorization(&headers, "Bearer", true).map(str::to_owned);
    let from_app = bearer.is_some();
    let token = bearer
        .or_else(|| web::cookie(&headers, "drive_token"))
        .filter(|t| !t.trim().is_empty());
    let identified = match token {
        Some(t) => state.identity.identify(&t).await.is_some(),
        None => false,
    };
    if !identified {
        return web::empty(StatusCode::UNAUTHORIZED);
    }
    let Some(page) = bandcamp_urls::release_page(web::query_param(&uri, "release").as_deref())
    else {
        return web::empty(StatusCode::BAD_REQUEST);
    };
    let stream = match state.bandcamp.stream_url(&page, track_id).await {
        Ok(s) => s,
        Err(FetchError::Cap(_)) => return web::empty(StatusCode::TOO_MANY_REQUESTS),
        Err(FetchError::Failed { status: 404, .. }) => return web::empty(StatusCode::NOT_FOUND),
        Err(FetchError::Timeout) => return web::empty(StatusCode::INTERNAL_SERVER_ERROR),
        Err(_) => return web::empty(StatusCode::BAD_GATEWAY),
    };
    let Some(stream) = stream else {
        let path = url::Url::parse(&page)
            .map(|u| u.path().to_owned())
            .unwrap_or_default();
        tracing::info!(track_id, path = %path, "No stream for track");
        return web::empty(StatusCode::NOT_FOUND);
    };
    let mut response = if web::query_param(&uri, "probe").as_deref() == Some("1") {
        web::empty(StatusCode::OK)
    } else if from_app {
        axum::Json(serde_json::json!({ "url": stream })).into_response()
    } else {
        // The target carries a signed token: logged never, cached never.
        let mut r = web::empty(StatusCode::FOUND);
        if let Ok(v) = HeaderValue::from_str(&stream) {
            r.headers_mut().insert(header::LOCATION, v);
        }
        r
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn artist_title(uri: &Uri) -> Option<(String, String)> {
    let artist =
        web::query_param(uri, "artist").filter(|a| !a.trim().is_empty() && utf16_len(a) <= 300)?;
    let title =
        web::query_param(uri, "title").filter(|t| !t.trim().is_empty() && utf16_len(t) <= 300)?;
    Some((artist, title))
}

/// `GET /api/discover/discogs/lookup?artist&title&release`.
pub async fn discogs_lookup(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let release = bind!(web::query_i64(&uri, "release"));
    if let Some(refused) = authorize(&state, &headers).await {
        return refused;
    }
    let Some((artist, title)) = artist_title(&uri) else {
        return web::error(StatusCode::BAD_REQUEST, "Artist and title, please");
    };
    match state
        .discogs
        .lookup(artist.trim(), title.trim(), release)
        .await
    {
        Ok(lookup) => web::json_ok(&lookup),
        Err(e) => crate_error("Discogs", &e),
    }
}

/// `GET /api/discover/soundcloud/find?url | artist&title&uploader`.
pub async fn soundcloud_find(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if let Some(refused) = authorize(&state, &headers).await {
        return refused;
    }
    if let Some(url) = web::query_param(&uri, "url") {
        let Some(page) = soundcloud::track_page(Some(&url)) else {
            return web::error(
                StatusCode::BAD_REQUEST,
                "Not a SoundCloud track URL (soundcloud.com/<artist>/<track>)",
            );
        };
        return match state.soundcloud.check(&page).await {
            Ok(Some(track)) => web::json_ok(&track),
            Ok(None) => web::error(
                StatusCode::NOT_FOUND,
                "SoundCloud has no public track at that URL",
            ),
            Err(e) => crate_error("SoundCloud", &e),
        };
    }
    let Some((artist, title)) = artist_title(&uri) else {
        return web::error(StatusCode::BAD_REQUEST, "Artist and title, please");
    };
    let uploader = web::query_param(&uri, "uploader");
    match state
        .soundcloud
        .guess(&artist, &title, uploader.as_deref())
        .await
    {
        Ok(Some(found)) => web::json_ok(&found),
        Ok(None) => web::error(
            StatusCode::NOT_FOUND,
            "Not at the uploader's or the artist's SoundCloud under that title",
        ),
        Err(e) => crate_error("SoundCloud", &e),
    }
}
