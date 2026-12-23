//! `/api/auth/*` (`AuthEndpoints.cs`, ADR 20261101-38) and the device sessions (ADR 20261220-52).
//!
//! The browser POSTs are strict same-origin, need `X-Requested-With: XMLHttpRequest`, and are rate
//! limited per client address. A device session (`Authorization: Device d1.…`) needs neither header:
//! the sealed value is the credential, and the PKCE code is the proof on `/device/code`.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use serde_json::json;

use super::cookie::{self, COOKIE_NAME, Payload};
use super::google::GrantStatus;
use super::pairing;
use super::tokens::TokenStatus;
use crate::AppState;
use crate::config::utf16_len;
use crate::web::{self, authorization, has_cookie, is_same_origin, no_store, request_host};

pub const DEVICE_SCHEME: &str = "Device";

/// Same origin, and the custom header only script on a permitted origin can add.
fn is_trusted_caller(headers: &HeaderMap, uri: &Uri) -> bool {
    is_same_origin(headers, &request_host(headers, uri))
        && headers
            .get("x-requested-with")
            .and_then(|v| v.to_str().ok())
            == Some("XMLHttpRequest")
}

fn unavailable() -> Response {
    web::error(StatusCode::SERVICE_UNAVAILABLE, "code_flow_unavailable")
}

fn with_cookie(mut response: Response, set_cookie: &str) -> Response {
    if let Ok(v) = HeaderValue::from_str(set_cookie) {
        response.headers_mut().append(header::SET_COOKIE, v);
    }
    response
}

fn bound(
    result: Result<Option<serde_json::Value>, StatusCode>,
) -> Result<Option<serde_json::Value>, Response> {
    result.map_err(web::empty)
}

/// `GET /api/auth/config`: whether the code flow is on. No secret in it, no cookie read.
pub async fn config(State(state): State<Arc<AppState>>) -> Response {
    no_store(web::json(
        StatusCode::OK,
        &json!({ "codeFlow": state.google.is_available() }),
    ))
}

/// `POST /api/auth/code`: a GIS popup code for a session cookie.
pub async fn code(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    let body = match bound(web::read_json_body(&headers, &body, false)) {
        Ok(b) => b,
        Err(r) => return r,
    };
    no_store(code_inner(&state, &headers, &uri, body.as_ref()).await)
}

async fn code_inner(
    state: &AppState,
    headers: &HeaderMap,
    uri: &Uri,
    body: Option<&serde_json::Value>,
) -> Response {
    if !is_trusted_caller(headers, uri) {
        return web::empty(StatusCode::FORBIDDEN);
    }
    let google = &state.google;
    let Some(sealer) = google.cookie.as_ref().filter(|_| google.is_available()) else {
        return unavailable();
    };
    let code = match web::str_field(body, "code") {
        Ok(Some(c)) if !c.trim().is_empty() && utf16_len(c) <= 2048 => c,
        Ok(_) => return web::empty(StatusCode::BAD_REQUEST),
        Err(s) => return web::empty(s),
    };

    let grant = google.exchange_code(code).await;
    let (GrantStatus::Ok, Some(access)) = (grant.status, grant.access_token.as_deref()) else {
        return web::error(StatusCode::BAD_REQUEST, "exchange_failed");
    };

    // The allowlist, at the door: a user who may not use the app gets no cookie, and the grant is handed back.
    if state.identity.identify(access).await.is_none() {
        google
            .revoke(grant.refresh_token.as_deref().unwrap_or(access))
            .await;
        return web::error(StatusCode::FORBIDDEN, "not_allowed");
    }

    let refresh = grant.refresh_token.as_deref().filter(|r| !r.is_empty());
    let body = json!({ "access_token": access, "expires_in": grant.expires_in, "persistent": refresh.is_some() });
    let response = web::json(StatusCode::OK, &body);
    match refresh {
        Some(rt) => {
            state.tokens.seed(rt, access, grant.expires_in);
            let now = state.clock.now();
            let value = sealer.protect(&Payload::new(rt, now.timestamp()));
            with_cookie(response, &cookie::set_cookie(&value, now))
        }
        None => {
            // Google only returns a refresh token for a new grant; the page then works for this hour.
            tracing::warn!(
                "Code exchange returned no refresh token; this sign-in is not persistent"
            );
            response
        }
    }
}

/// `POST /api/auth/token`: an access token from the session cookie, or from `Authorization: Device`.
pub async fn token(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    let body = match bound(web::read_json_body(&headers, &body, false)) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let force = match web::bool_field(body.as_ref(), "force") {
        Ok(f) => f == Some(true),
        Err(s) => return web::empty(s),
    };
    if let Some(device_session) = authorization(&headers, DEVICE_SCHEME, false) {
        return no_store(device_token(&state, device_session, force).await);
    }
    no_store(cookie_token(&state, &headers, &uri, force).await)
}

async fn cookie_token(state: &AppState, headers: &HeaderMap, uri: &Uri, force: bool) -> Response {
    if !is_trusted_caller(headers, uri) {
        return web::empty(StatusCode::FORBIDDEN);
    }
    let google = &state.google;
    let Some(sealer) = google.cookie.as_ref().filter(|_| google.is_available()) else {
        return unavailable();
    };

    let raw = web::cookie(headers, COOKIE_NAME);
    let Some(session) = sealer.unprotect(raw.as_deref()) else {
        let response = web::error(StatusCode::UNAUTHORIZED, "signed_out");
        return if raw.is_some() {
            with_cookie(response, &cookie::deleted_cookie())
        } else {
            response
        };
    };

    let result = state.tokens.get(&session.refresh_token, None, force).await;
    match result.status {
        TokenStatus::Ok => {
            // Sliding: another 180 days from now, resealed under the current key.
            let value = sealer.protect(&Payload::new(&session.refresh_token, session.issued_at));
            let response = web::json(
                StatusCode::OK,
                &json!({ "access_token": result.access_token, "expires_in": result.expires_in }),
            );
            with_cookie(response, &cookie::set_cookie(&value, state.clock.now()))
        }
        TokenStatus::InvalidGrant => with_cookie(
            web::error(StatusCode::UNAUTHORIZED, "invalid_grant"),
            &cookie::deleted_cookie(),
        ),
        TokenStatus::NotAllowed => with_cookie(
            web::error(StatusCode::FORBIDDEN, "not_allowed"),
            &cookie::deleted_cookie(),
        ),
        TokenStatus::Failed => web::error(StatusCode::BAD_GATEWAY, "upstream"),
    }
}

async fn device_token(state: &AppState, device_session: &str, force: bool) -> Response {
    let Some(sealer) = state.google.device.as_ref() else {
        return unavailable();
    };
    let Some(session) = sealer.unprotect(Some(device_session)) else {
        return web::error(StatusCode::UNAUTHORIZED, "signed_out");
    };
    let result = state
        .tokens
        .get(&session.refresh_token, session.client_id.as_deref(), force)
        .await;
    match result.status {
        TokenStatus::Ok => {
            // The same session back, resealed under the current key, so a key rotation reaches devices too.
            let resealed = sealer.protect(&session);
            web::json(
                StatusCode::OK,
                &json!({
                    "access_token": result.access_token,
                    "expires_in": result.expires_in,
                    "device_session": resealed,
                }),
            )
        }
        TokenStatus::InvalidGrant => web::error(StatusCode::UNAUTHORIZED, "invalid_grant"),
        TokenStatus::NotAllowed => web::error(StatusCode::FORBIDDEN, "not_allowed"),
        TokenStatus::Failed => web::error(StatusCode::BAD_GATEWAY, "upstream"),
    }
}

/// `POST /api/auth/logout`: revokes the grant at Google and clears the cookie.
pub async fn logout(State(state): State<Arc<AppState>>, headers: HeaderMap, uri: Uri) -> Response {
    if !is_trusted_caller(&headers, &uri) {
        return no_store(web::empty(StatusCode::FORBIDDEN));
    }
    let raw = web::cookie(&headers, COOKIE_NAME);
    if let Some(session) = state
        .google
        .cookie
        .as_ref()
        .and_then(|s| s.unprotect(raw.as_deref()))
    {
        state.tokens.forget(&session.refresh_token);
        state.google.revoke(&session.refresh_token).await;
    }
    let response = no_store(web::empty(StatusCode::NO_CONTENT));
    if has_cookie(&headers, COOKIE_NAME) {
        with_cookie(response, &cookie::deleted_cookie())
    } else {
        response
    }
}

/// `POST /api/auth/device/code`: a native PKCE code for `{device_session, access_token, expires_in}`.
pub async fn device_code(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match bound(web::read_json_body(&headers, &body, true)) {
        Ok(b) => b,
        Err(r) => return r,
    };
    no_store(device_code_inner(&state, body.as_ref()).await)
}

async fn device_code_inner(state: &AppState, body: Option<&serde_json::Value>) -> Response {
    let Some(sealer) = state.google.device.as_ref() else {
        return unavailable();
    };
    let fields = (
        web::str_field(body, "code"),
        web::str_field(body, "code_verifier"),
        web::str_field(body, "redirect_uri"),
        web::str_field(body, "client_id"),
    );
    let (Ok(Some(code)), Ok(verifier), Ok(redirect_uri), Ok(Some(client_id))) = fields else {
        return web::error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let (verifier, redirect_uri) = (verifier.unwrap_or(""), redirect_uri.unwrap_or(""));
    let code_ok = !code.trim().is_empty() && utf16_len(code) <= 2048;
    let Some(shape) = DeviceCode::shape(verifier, redirect_uri).filter(|_| code_ok) else {
        return web::error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    if !state.identity.client_ids().iter().any(|id| id == client_id) {
        return web::error(StatusCode::BAD_REQUEST, "unknown_client");
    }

    let grant = match shape {
        DeviceCode::Pkce => {
            state
                .google
                .exchange_device_code(code, verifier, redirect_uri, client_id)
                .await
        }
        // Server auth codes are issued to the web client only, and only it has a secret to redeem them.
        DeviceCode::ServerAuthCode if client_id == state.google.client_id => {
            state.google.exchange_server_auth_code(code).await
        }
        DeviceCode::ServerAuthCode => {
            return web::error(StatusCode::BAD_REQUEST, "invalid_request");
        }
    };
    let (GrantStatus::Ok, Some(access)) = (grant.status, grant.access_token.as_deref()) else {
        return web::error(StatusCode::BAD_REQUEST, "exchange_failed");
    };
    if state.identity.identify(access).await.is_none() {
        state
            .google
            .revoke(grant.refresh_token.as_deref().unwrap_or(access))
            .await;
        return web::error(StatusCode::FORBIDDEN, "not_allowed");
    }
    let Some(rt) = grant.refresh_token.as_deref().filter(|r| !r.is_empty()) else {
        // A device session is a sealed refresh token; without one there is nothing to hand out.
        return web::error(StatusCode::BAD_REQUEST, "no_refresh_token");
    };

    state.tokens.seed(rt, access, grant.expires_in);
    let payload = Payload {
        refresh_token: rt.to_owned(),
        issued_at: state.clock.now().timestamp(),
        client_id: Some(client_id.to_owned()),
        user: None,
    };
    web::json(
        StatusCode::OK,
        &json!({ "device_session": sealer.protect(&payload), "access_token": access, "expires_in": grant.expires_in }),
    )
}

/// The two kinds of code a device may bring to `/api/auth/device/code`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeviceCode {
    /// A native PKCE code: a 43 to 128 character verifier (RFC 7636) and the client's redirect URI.
    Pkce,
    /// An Authorization API server auth code: no verifier and no redirect URI (both empty).
    ServerAuthCode,
}

impl DeviceCode {
    fn shape(verifier: &str, redirect_uri: &str) -> Option<Self> {
        if verifier.is_empty() && redirect_uri.is_empty() {
            return Some(Self::ServerAuthCode);
        }
        let redirect_ok = !redirect_uri.trim().is_empty() && utf16_len(redirect_uri) <= 2048;
        ((43..=128).contains(&verifier.len()) && redirect_ok).then_some(Self::Pkce)
    }
}

/// `POST /api/auth/device/logout`: ends that device's session. A refresh token issued to an Android
/// client is revoked at Google. One issued to the web client (from a server auth code) is only
/// forgotten: Google documents revocation as removing the grant, and the browser shares that grant.
pub async fn device_logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let Some(sealer) = state.google.device.as_ref() else {
        return no_store(unavailable());
    };
    let Some(session) = sealer.unprotect(authorization(&headers, DEVICE_SCHEME, false)) else {
        return no_store(web::error(StatusCode::UNAUTHORIZED, "signed_out"));
    };
    state.tokens.forget(&session.refresh_token);
    if !state.google.is_web_client(session.client_id.as_deref()) {
        state.google.revoke(&session.refresh_token).await;
    }
    no_store(web::empty(StatusCode::NO_CONTENT))
}

/// The access token behind the session cookie on this request, for the audio proxy. `None` when
/// there is no valid session: the proxy then falls back to `drive_token`. Never writes the cookie.
pub async fn session_access_token(state: &AppState, headers: &HeaderMap) -> Option<String> {
    let google = &state.google;
    if !google.is_available() {
        return None;
    }
    let session = google
        .cookie
        .as_ref()?
        .unprotect(web::cookie(headers, COOKIE_NAME).as_deref())?;
    let result = state.tokens.get(&session.refresh_token, None, false).await;
    (result.status == TokenStatus::Ok)
        .then_some(result.access_token)
        .flatten()
}

/// `POST /api/auth/pair/start`: a pairing code for a device that cannot sign in to Google itself.
/// Body (optional): `{name}`. Answer: `{code, poll_secret, path, expires_in, interval}`.
pub async fn pair_start(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match bound(web::read_json_body(&headers, &body, false)) {
        Ok(b) => b,
        Err(r) => return r,
    };
    if state.google.device.is_none() || !state.google.is_available() {
        return no_store(unavailable());
    }
    let name = match web::str_field(body.as_ref(), "name") {
        Ok(n) => n.unwrap_or(""),
        Err(s) => return no_store(web::empty(s)),
    };
    let Some(started) = state.pairings.start(name) else {
        return no_store(web::error(StatusCode::SERVICE_UNAVAILABLE, "busy"));
    };
    no_store(web::json(
        StatusCode::OK,
        &json!({
            "code": started.code,
            "poll_secret": started.poll_secret,
            "path": format!("/pair?code={}", started.code),
            "expires_in": pairing::TTL_SECONDS,
            "interval": pairing::POLL_INTERVAL_SECONDS,
        }),
    ))
}

/// `POST /api/auth/pair/poll`: `{poll_secret}` → `{status: "pending"}`, or once approved
/// `{status: "approved", device_session, access_token, expires_in}`; `400 expired` when the code is gone.
pub async fn pair_poll(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = match bound(web::read_json_body(&headers, &body, true)) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Some(sealer) = state.google.device.as_ref() else {
        return no_store(unavailable());
    };
    let secret = match web::str_field(body.as_ref(), "poll_secret") {
        Ok(Some(s)) if !s.is_empty() && s.len() <= 128 => s,
        _ => return no_store(web::error(StatusCode::BAD_REQUEST, "invalid_request")),
    };
    let rt = match state.pairings.poll(secret) {
        pairing::Poll::Pending => {
            return no_store(web::json(StatusCode::OK, &json!({ "status": "pending" })));
        }
        pairing::Poll::Expired => return no_store(web::error(StatusCode::BAD_REQUEST, "expired")),
        pairing::Poll::Approved(rt) => rt,
    };
    let web_client = state.google.client_id.clone();
    let result = state.tokens.get(&rt, Some(&web_client), false).await;
    let response = match result.status {
        TokenStatus::Ok => {
            // The browser's grant, as a device session of the web client: signing the device out
            // forgets it and leaves the browser signed in (`device_logout`).
            let payload = Payload {
                refresh_token: rt,
                issued_at: state.clock.now().timestamp(),
                client_id: Some(web_client),
                user: None,
            };
            web::json(
                StatusCode::OK,
                &json!({
                    "status": "approved",
                    "device_session": sealer.protect(&payload),
                    "access_token": result.access_token,
                    "expires_in": result.expires_in,
                }),
            )
        }
        TokenStatus::InvalidGrant => web::error(StatusCode::BAD_REQUEST, "expired"),
        TokenStatus::NotAllowed => web::error(StatusCode::FORBIDDEN, "not_allowed"),
        TokenStatus::Failed => web::error(StatusCode::BAD_GATEWAY, "upstream"),
    };
    no_store(response)
}

/// `GET /pair?code=…`: the approve page, opened from the device's QR code or typed in.
pub async fn pair_page(uri: Uri) -> Response {
    let code = web::query_param(&uri, "code")
        .and_then(|c| pairing::normalize(&c))
        .map(|c| pairing::display(&c))
        .unwrap_or_default();
    pair_html(
        StatusCode::OK,
        &format!(
            r#"<h1>Pair a device</h1>
<p>Enter the code your TV, phone or car shows. It gets its own sign-in to your Traktor collection.</p>
<form method="post" action="/api/auth/pair/approve">
<input name="code" value="{code}" placeholder="XXXX-XXXX" autocomplete="off" autocapitalize="characters" required>
<button type="submit">Pair</button>
</form>
<p class="small">You need to be signed in on this browser. Not yet? <a href="/">Sign in</a>, then open this page again.</p>"#
        ),
    )
}

/// `POST /api/auth/pair/approve` (an HTML form): the signed-in browser approves a code.
pub async fn pair_approve(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    // A form cannot add X-Requested-With; a same-origin Origin plus the strict cookie is the check.
    if !is_same_origin(&headers, &request_host(&headers, &uri)) {
        return web::empty(StatusCode::FORBIDDEN);
    }
    let code = url::form_urlencoded::parse(&body)
        .find(|(k, _)| k == "code")
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default();
    let google = &state.google;
    let session = google
        .cookie
        .as_ref()
        .filter(|_| google.is_available() && google.device.is_some())
        .and_then(|s| s.unprotect(web::cookie(&headers, COOKIE_NAME).as_deref()));
    let Some(session) = session else {
        return pair_html(
            StatusCode::UNAUTHORIZED,
            r#"<h1>Sign in first</h1>
<p><a href="/">Sign in on the website</a> in this browser, then scan the code or open the link again.</p>"#,
        );
    };
    // The allowlist, and a grant that still works: a dead session must not pair anything.
    let result = state.tokens.get(&session.refresh_token, None, false).await;
    match result.status {
        TokenStatus::Ok => {}
        TokenStatus::NotAllowed => {
            return pair_html(
                StatusCode::FORBIDDEN,
                "<h1>Not allowed</h1><p>This account may not use the app.</p>",
            );
        }
        TokenStatus::InvalidGrant => {
            return pair_html(
                StatusCode::UNAUTHORIZED,
                r#"<h1>Sign in again</h1><p>Your session has ended. <a href="/">Sign in</a>, then open the link again.</p>"#,
            );
        }
        TokenStatus::Failed => {
            return pair_html(
                StatusCode::BAD_GATEWAY,
                r#"<h1>Try again</h1><p>Google did not answer. <a href="/pair">Try again</a> in a moment.</p>"#,
            );
        }
    }
    match state.pairings.approve(&code, &session.refresh_token) {
        pairing::Approval::Approved(name) => pair_html(
            StatusCode::OK,
            &format!(
                "<h1>Paired</h1><p>{} signs in within a few seconds. You can close this page.</p>",
                html_escape(&name)
            ),
        ),
        pairing::Approval::Unknown => pair_html(
            StatusCode::BAD_REQUEST,
            r#"<h1>Code not found</h1><p>It is wrong, already used or older than ten minutes. Start again on the device, then <a href="/pair">enter the new code</a>.</p>"#,
        ),
    }
}

pub(crate) fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn pair_html(status: StatusCode, body: &str) -> Response {
    html_page(status, "Pair a device", body)
}

/// A small standalone page: no script, not frameable, never cached.
pub(crate) fn html_page(status: StatusCode, title: &str, body: &str) -> Response {
    let page = format!(
        r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title} · Cloud Booth</title>
<style>body{{font-family:system-ui,sans-serif;background:#141414;color:#e8e8e8;max-width:28rem;margin:3rem auto;padding:0 1rem;line-height:1.5}}
h1{{color:#ff6a00}}a{{color:#ff9a4d}}input,button{{font-size:1.4rem;padding:.6rem .8rem;border-radius:.4rem;border:1px solid #444}}
input{{background:#0c0f14;color:#fff;width:10ch;letter-spacing:.1em;text-transform:uppercase}}button{{background:#ff6a00;color:#000;border:0;font-weight:600;margin-left:.5rem}}
.small{{font-size:.9rem;color:#aaa}}</style></head>
<body>{body}</body></html>"#
    );
    let mut response = (
        status,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        )],
        page,
    )
        .into_response();
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    response
        .headers_mut()
        .insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    no_store(response)
}

#[cfg(test)]
mod tests {
    use super::DeviceCode;

    #[test]
    fn device_code_shapes() {
        let verifier = "v".repeat(43);
        let long = "v".repeat(129);
        let cases: &[(&str, &str, Option<DeviceCode>)] = &[
            ("", "", Some(DeviceCode::ServerAuthCode)),
            (&verifier, "app:/oauth2redirect", Some(DeviceCode::Pkce)),
            (&verifier, "", None),
            ("", "app:/oauth2redirect", None),
            ("short", "app:/oauth2redirect", None),
            (&long, "app:/oauth2redirect", None),
            (&verifier, "   ", None),
        ];
        for (verifier, redirect, want) in cases {
            assert_eq!(
                DeviceCode::shape(verifier, redirect),
                *want,
                "{verifier:?} {redirect:?}"
            );
        }
    }
}
