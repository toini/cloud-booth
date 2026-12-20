//! The Drive and Cast media relays (`Program.cs`). Cloud Run caps a non-streamed response at 32 MiB
//! and a DJ set is 1-2 GB, so a range request is answered in slices of at most 8 MiB with the true
//! total in `Content-Range`, and an unranged one streams chunked with no `Content-Length`.

use std::sync::{Arc, LazyLock};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, Response, StatusCode, Uri, header};
use regex::Regex;

use crate::auth::endpoints::session_access_token;
use crate::cast::Verdict;
use crate::transport::OutRequest;
use crate::web::{self, is_allowed_proxy_caller, request_host};
use crate::{AppState, re};

pub const MAX_SLICE_BYTES: u64 = 8 * 1024 * 1024;
/// Set by auth.js, scoped to /api/proxy/: the fallback when there is no server session.
pub const PROXY_TOKEN_COOKIE: &str = "drive_token";
pub const DRIVE_FILES_URL: &str = "https://www.googleapis.com/drive/v3/files";

static RANGE: LazyLock<Regex> = LazyLock::new(|| re(r"bytes=(\d+)-(\d*)"));

/// Parses `bytes=start-end` into the slice to ask Drive for, capped at 8 MiB.
#[must_use]
pub fn parse_range(header: Option<&str>) -> Option<(u64, u64)> {
    let header = header.filter(|h| !h.trim().is_empty())?;
    let m = RANGE.captures(header)?;
    let start: u64 = m.get(1)?.as_str().parse().ok()?;
    let requested_end = match m.get(2).map(|g| g.as_str()).filter(|s| !s.is_empty()) {
        Some(end) => end.parse().ok()?,
        None => u64::MAX,
    };
    // Chrome opens media with "bytes=0-", i.e. the whole file. Clamp it.
    Some((
        start,
        requested_end.min(start.saturating_add(MAX_SLICE_BYTES - 1)),
    ))
}

/// True (and the 403 to send) when the loose same-origin check fails.
fn reject_caller(headers: &HeaderMap, uri: &Uri, route: &str) -> Option<Response<Body>> {
    if is_allowed_proxy_caller(headers, &request_host(headers, uri)) {
        return None;
    }
    let h = |name| {
        headers
            .get(name)
            .and_then(|v: &HeaderValue| v.to_str().ok())
            .unwrap_or("")
    };
    tracing::warn!(
        route,
        origin = h(header::ORIGIN),
        referer = h(header::REFERER),
        user_agent = h(header::USER_AGENT),
        "Rejected proxy request"
    );
    Some(web::empty(StatusCode::FORBIDDEN))
}

/// `GET|HEAD /api/proxy/drive/{fileId}`: the browser's player.
pub async fn drive(
    State(state): State<Arc<AppState>>,
    Path(file_id): Path<String>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
) -> Response<Body> {
    // Checked before anything else, so a rejection never depends on the rest of the request.
    if let Some(r) = reject_caller(&headers, &uri, "drive") {
        return r;
    }
    if file_id.trim().is_empty() {
        return web::empty(StatusCode::BAD_REQUEST);
    }
    // The server session first, then the page-set cookie.
    let token = match session_access_token(&state, &headers).await {
        Some(t) => Some(t),
        None => web::cookie(&headers, PROXY_TOKEN_COOKIE).filter(|t| !t.trim().is_empty()),
    };
    let Some(token) = token else {
        return web::empty(StatusCode::BAD_REQUEST);
    };
    relay(&state, &method, &headers, &file_id, &token).await
}

/// `GET|HEAD /api/proxy/cast/{fileId}?ticket=`: a Cast device or Media3. Cookies are ignored.
pub async fn cast(
    State(state): State<Arc<AppState>>,
    Path(file_id): Path<String>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
) -> Response<Body> {
    if let Some(r) = reject_caller(&headers, &uri, "cast") {
        return r;
    }
    let ticket = web::query_param(&uri, "ticket");
    let check = state.cast.validate(ticket.as_deref(), Some(&file_id));
    if check.verdict != Verdict::Ok {
        // Never the ticket itself: the verdict tells a forged one from an old one.
        tracing::info!(file_id = %file_id, verdict = ?check.verdict, "Refused Cast ticket");
        return web::empty(StatusCode::FORBIDDEN);
    }
    let Some(token) = state.cast.token_for(&check.grant_id) else {
        tracing::info!(file_id = %file_id, "Cast ticket has no token behind it");
        let mut response = web::empty(StatusCode::UNAUTHORIZED);
        response
            .headers_mut()
            .insert("x-cast-ticket", HeaderValue::from_static("no-token"));
        return response;
    };
    relay(&state, &method, &headers, &file_id, &token).await
}

/// Relays one (ranged) read of a Drive file with the given token.
async fn relay(
    state: &AppState,
    method: &Method,
    headers: &HeaderMap,
    file_id: &str,
    token: &str,
) -> Response<Body> {
    let head = method == Method::HEAD;
    let encoded = percent_encoding::utf8_percent_encode(file_id, crate::URI_DATA).to_string();
    let mut request = OutRequest::new(
        if head { Method::HEAD } else { Method::GET },
        format!("{}/{encoded}?alt=media", state.drive_files_url),
    )
    .header(header::AUTHORIZATION, &format!("Bearer {token}"));
    let slice = parse_range(headers.get(header::RANGE).and_then(|v| v.to_str().ok()));
    if let Some((start, end)) = slice {
        request = request.header(header::RANGE, &format!("bytes={start}-{end}"));
    }

    let upstream = match state.drive.send(request).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(file_id, error = %e, "Drive relay failed");
            return web::empty(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    if !upstream.status.is_success() {
        // The real status, so the client can tell 401 (expired token) from 404 (missing file).
        tracing::info!(file_id, status = upstream.status.as_u16(), "Drive refused");
        return web::empty(upstream.status);
    }

    let ranged = slice.is_some() && upstream.status == StatusCode::PARTIAL_CONTENT;
    let mut builder = Response::builder()
        .status(if ranged {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header(
            header::CONTENT_TYPE,
            upstream
                .headers
                .get(header::CONTENT_TYPE)
                .cloned()
                .unwrap_or(HeaderValue::from_static("application/octet-stream")),
        )
        .header(header::ACCEPT_RANGES, "bytes")
        // The request carries a bearer token; never let a shared cache keep the body.
        .header(header::CACHE_CONTROL, "private, no-store");
    if ranged {
        // A bounded slice: safe to declare a length. Unranged deliberately has none (chunked).
        for name in [header::CONTENT_RANGE, header::CONTENT_LENGTH] {
            if let Some(v) = upstream.headers.get(&name) {
                builder = builder.header(name, v.clone());
            }
        }
    }
    let body = if head {
        Body::empty()
    } else if ranged {
        upstream.body
    } else {
        // Hide the size hint so hyper streams it chunked, as Kestrel did, instead of declaring
        // the whole file's length.
        Body::from_stream(upstream.body.into_data_stream())
    };
    builder
        .body(body)
        .unwrap_or_else(|_| web::empty(StatusCode::INTERNAL_SERVER_ERROR))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_are_capped_at_eight_mebibytes() {
        assert_eq!(
            parse_range(Some("bytes=0-")),
            Some((0, MAX_SLICE_BYTES - 1))
        );
        assert_eq!(parse_range(Some("bytes=100-199")), Some((100, 199)));
        assert_eq!(
            parse_range(Some("bytes=10-999999999")),
            Some((10, 10 + MAX_SLICE_BYTES - 1))
        );
        assert_eq!(parse_range(Some("items=1-2")), None);
        assert_eq!(parse_range(None), None);
    }
}
