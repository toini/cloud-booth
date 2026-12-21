//! `/api/auth/*` and the audio proxy in the real router (`AuthEndpointTests.cs`, ADR 20261101-38),
//! plus the device sessions (ADR 20261220-52), with every outbound call answered by `FakeGoogle`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::*;

/// What auth.js sends: same origin, the CSRF header, JSON, and the session cookie if any.
fn auth_post(
    path: &str,
    body: &serde_json::Value,
    session: Option<&str>,
    origin: Option<&str>,
    csrf: bool,
) -> Request<Body> {
    let mut b = post(path).header("content-type", "application/json");
    if let Some(o) = origin {
        b = b.header("origin", o);
    }
    if csrf {
        b = b.header("x-requested-with", "XMLHttpRequest");
    }
    if let Some(s) = session {
        b = b.header("cookie", format!("tgd_session={s}"));
    }
    b.body(Body::from(body.to_string())).unwrap()
}

fn trusted(path: &str, body: serde_json::Value, session: Option<&str>) -> Request<Body> {
    auth_post(path, &body, session, Some("http://localhost"), true)
}

async fn sign_in(host: &Host, code: &str) -> String {
    let response = host
        .send(trusted(
            "/api/auth/code",
            serde_json::json!({ "code": code }),
            None,
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    session_value(&response).unwrap()
}

#[tokio::test]
async fn config_says_the_code_flow_is_on_only_with_the_secrets() {
    let on_host = host(&on(1000));
    let r = on_host
        .send(get("/api/auth/config").body(Body::empty()).unwrap())
        .await;
    assert_eq!(r.headers()["cache-control"], "no-store");
    assert_eq!(body_json(r).await["codeFlow"], true);

    let off = host(&[]);
    let r = off
        .send(get("/api/auth/config").body(Body::empty()).unwrap())
        .await;
    assert_eq!(body_json(r).await["codeFlow"], false);
}

#[tokio::test]
async fn flag_off_the_endpoints_say_unavailable_and_the_proxy_still_takes_drive_token() {
    let host = host(&[]);
    let code = host
        .send(trusted(
            "/api/auth/code",
            serde_json::json!({ "code": "code-toni" }),
            None,
        ))
        .await;
    assert_eq!(code.status(), StatusCode::SERVICE_UNAVAILABLE);
    let token = host
        .send(trusted("/api/auth/token", serde_json::json!({}), None))
        .await;
    assert_eq!(token.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body_json(token).await["error"], "code_flow_unavailable");

    let relayed = host
        .send(
            get("/api/proxy/drive/file-1")
                .header("cookie", "drive_token=page-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(relayed.status(), StatusCode::OK);
    assert_eq!(
        host.google.drive_authorizations(),
        [Some("Bearer page-token".to_owned())]
    );
    assert_eq!(host.google.count("authorization_code"), 0);
}

#[tokio::test]
async fn sign_in_sets_a_sealed_httponly_strict_cookie_and_returns_only_the_access_token() {
    let host = host(&on(1000));
    let response = host
        .send(trusted(
            "/api/auth/code",
            serde_json::json!({ "code": "code-toni" }),
            None,
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let cookie = set_cookie(&response).unwrap().to_lowercase();
    let body = body_string(response).await;
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["access_token"], "fixture-access-token");
    assert_eq!(json["persistent"], true);
    assert!(!body.contains("rt-toni"));

    for part in [
        "httponly",
        "secure",
        "samesite=strict",
        "path=/api/",
        "max-age=15552000",
    ] {
        assert!(cookie.contains(part), "{part} in {cookie}");
    }
    assert!(!cookie.contains("rt-toni"));
}

#[tokio::test]
async fn token_comes_from_the_session_and_slides_the_cookie() {
    let host = host(&on(1000));
    let session = sign_in(&host, "code-toni").await;
    let response = host
        .send(trusted(
            "/api/auth/token",
            serde_json::json!({}),
            Some(&session),
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(session_value(&response).is_some()); // re-issued: another 180 days
    let json = body_json(response).await;
    assert_eq!(json["access_token"], "fixture-access-token");
    assert!((3500..=3600).contains(&json["expires_in"].as_i64().unwrap()));
    assert_eq!(host.google.count("refresh_token"), 0); // the exchange's token was cached
}

#[tokio::test]
async fn near_expiry_the_token_endpoint_refreshes_with_google() {
    let host = host(&on(1000));
    host.google
        .expires_in
        .store(200, std::sync::atomic::Ordering::SeqCst); // inside the 5 min lead
    let session = sign_in(&host, "code-toni").await;
    for i in 1..=3 {
        let response = host
            .send(trusted(
                "/api/auth/token",
                serde_json::json!({}),
                Some(&session),
            ))
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(host.google.count("refresh_token"), i);
    }
    assert_eq!(
        host.google.calls().last().unwrap().form["refresh_token"],
        "rt-toni"
    );
}

#[tokio::test]
async fn invalid_grant_clears_the_cookie_and_says_so() {
    let host = host(&on(1000));
    host.google
        .expires_in
        .store(200, std::sync::atomic::Ordering::SeqCst);
    let session = sign_in(&host, "code-toni").await;
    host.google.revoke("rt-toni");
    let response = host
        .send(trusted(
            "/api/auth/token",
            serde_json::json!({}),
            Some(&session),
        ))
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(
        set_cookie(&response)
            .unwrap()
            .to_lowercase()
            .contains("expires=thu, 01 jan 1970")
    );
    assert_eq!(body_json(response).await["error"], "invalid_grant");
}

#[tokio::test]
async fn no_cookie_or_a_forged_one_is_signed_out() {
    let host = host(&on(1000));
    let none = host
        .send(trusted("/api/auth/token", serde_json::json!({}), None))
        .await;
    assert_eq!(none.status(), StatusCode::UNAUTHORIZED);
    assert!(set_cookie(&none).is_none());
    assert_eq!(body_json(none).await["error"], "signed_out");

    let forged = host
        .send(trusted(
            "/api/auth/token",
            serde_json::json!({}),
            Some("s1.00000000.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
        ))
        .await;
    assert_eq!(forged.status(), StatusCode::UNAUTHORIZED);
    assert!(set_cookie(&forged).is_some()); // cleared
}

#[tokio::test]
async fn a_user_off_the_allowlist_gets_no_cookie_and_the_grant_is_revoked() {
    let host = host(&on(1000));
    let response = host
        .send(trusted(
            "/api/auth/code",
            serde_json::json!({ "code": "code-mallory" }),
            None,
        ))
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(set_cookie(&response).is_none());
    assert_eq!(host.google.revoke_calls(), ["rt-mallory"]);
}

#[tokio::test]
async fn a_code_google_refuses_is_a_400_without_a_cookie() {
    let host = host(&on(1000));
    let response = host
        .send(trusted(
            "/api/auth/code",
            serde_json::json!({ "code": "code-bogus" }),
            None,
        ))
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(set_cookie(&response).is_none());
}

#[tokio::test]
async fn no_refresh_token_in_the_exchange_signs_in_without_persisting() {
    let host = host(&on(1000));
    let response = host
        .send(trusted(
            "/api/auth/code",
            serde_json::json!({ "code": "code-noref" }),
            None,
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(set_cookie(&response).is_none());
    assert_eq!(body_json(response).await["persistent"], false);
}

#[tokio::test]
async fn other_origins_no_origin_and_no_csrf_header_are_refused() {
    for path in ["/api/auth/code", "/api/auth/token", "/api/auth/logout"] {
        let host = host(&on(1000));
        let session = sign_in(&host, "code-toni").await;
        let body = serde_json::json!({ "code": "code-toni" });
        for request in [
            auth_post(
                path,
                &body,
                Some(&session),
                Some("https://evil.example"),
                true,
            ),
            auth_post(path, &body, Some(&session), None, true),
            auth_post(path, &body, Some(&session), Some("null"), true),
            auth_post(path, &body, Some(&session), Some("http://localhost"), false),
        ] {
            let response = host.send(request).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
            assert!(set_cookie(&response).is_none());
        }
        assert_eq!(host.google.count("authorization_code"), 1); // only sign_in's
        assert!(host.google.revoke_calls().is_empty());
    }
}

#[tokio::test]
async fn logout_revokes_at_google_and_clears_the_cookie() {
    let host = host(&on(1000));
    let session = sign_in(&host, "code-toni").await;
    let response = host
        .send(trusted(
            "/api/auth/logout",
            serde_json::json!({}),
            Some(&session),
        ))
        .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(host.google.revoke_calls(), ["rt-toni"]);
    assert!(
        set_cookie(&response)
            .unwrap()
            .to_lowercase()
            .contains("expires=thu, 01 jan 1970")
    );

    // The cookie a stolen copy would replay is dead too: Google refuses the grant.
    let after = host
        .send(trusted(
            "/api/auth/token",
            serde_json::json!({ "force": true }),
            Some(&session),
        ))
        .await;
    assert_eq!(after.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_proxy_uses_the_session_token_over_drive_token() {
    let host = host(&on(1000));
    let session = sign_in(&host, "code-toni").await;
    let response = host
        .send(
            get("/api/proxy/drive/file-1")
                .header(
                    "cookie",
                    format!("tgd_session={session}; drive_token=stale-page-token"),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(set_cookie(&response).is_none()); // the proxy never writes the session cookie
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    assert_eq!(response.headers()["accept-ranges"], "bytes");
    assert!(response.headers().get("content-length").is_none()); // unranged: chunked
    assert_eq!(body_string(response).await, "audio");
    assert_eq!(
        host.google.drive_authorizations(),
        [Some("Bearer fixture-access-token".to_owned())]
    );
}

#[tokio::test]
async fn the_proxy_falls_back_to_drive_token_when_the_session_is_dead() {
    let host = host(&on(1000));
    let response = host
        .send(
            get("/api/proxy/drive/file-1")
                .header(
                    "cookie",
                    "tgd_session=s1.bogus.AAAA; drive_token=page-token",
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        host.google.drive_authorizations(),
        [Some("Bearer page-token".to_owned())]
    );
}

#[tokio::test]
async fn the_proxy_needs_a_token_and_our_own_pages() {
    let host = host(&on(1000));
    let none = host
        .send(get("/api/proxy/drive/file-1").body(Body::empty()).unwrap())
        .await;
    assert_eq!(none.status(), StatusCode::BAD_REQUEST);
    let evil = host
        .send(
            get("/api/proxy/drive/file-1")
                .header("cookie", "drive_token=page-token")
                .header("referer", "https://evil.example/")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(evil.status(), StatusCode::FORBIDDEN);
    let cast_receiver = host
        .send(
            get("/api/proxy/drive/file-1")
                .header("cookie", "drive_token=page-token")
                .header("origin", "https://www.gstatic.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(cast_receiver.status(), StatusCode::OK);
}

#[tokio::test]
async fn the_proxy_asks_drive_for_a_capped_slice() {
    let host = host(&on(1000));
    let response = host
        .send(
            get("/api/proxy/drive/file-1")
                .header("cookie", "drive_token=page-token")
                .header("range", "bytes=0-")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    // The fake answers 200, not 206, so this is relayed unranged.
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn the_cast_route_ignores_the_session_cookie() {
    let host = host(&on(1000));
    let session = sign_in(&host, "code-toni").await;
    let response = host
        .send(
            get("/api/proxy/cast/file-1")
                .header("cookie", format!("tgd_session={session}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(host.google.drive_authorizations().is_empty());
}

#[tokio::test]
async fn token_requests_are_rate_limited() {
    let host = host(&on(3));
    let mut statuses = Vec::new();
    for _ in 0..5 {
        statuses.push(
            host.send(trusted("/api/auth/token", serde_json::json!({}), None))
                .await
                .status(),
        );
    }
    assert_eq!(
        statuses,
        [
            StatusCode::UNAUTHORIZED,
            StatusCode::UNAUTHORIZED,
            StatusCode::UNAUTHORIZED,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::TOO_MANY_REQUESTS
        ]
    );
}

#[tokio::test]
async fn the_rate_limit_is_per_forwarded_client_address() {
    let host = host(&on(1));
    let from = |ip: &str| {
        let mut r = trusted("/api/auth/token", serde_json::json!({}), None);
        r.headers_mut()
            .insert("x-forwarded-for", ip.parse().unwrap());
        r
    };
    assert_eq!(
        host.send(from("10.0.0.1")).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        host.send(from("10.0.0.1")).await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        host.send(from("10.0.0.2")).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

// --- Device sessions (ADR 20261220-52) ---

const VERIFIER: &str = "a-pkce-code-verifier-that-is-at-least-43-characters-long";

fn device_code_request(code: &str, client_id: &str) -> Request<Body> {
    // No Origin and no X-Requested-With: a native app sends neither.
    post("/api/auth/device/code")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "code": code,
                "code_verifier": VERIFIER,
                "redirect_uri": ANDROID_REDIRECT,
                "client_id": client_id,
            })
            .to_string(),
        ))
        .unwrap()
}

fn device_post(path: &str, device_session: &str, body: serde_json::Value) -> Request<Body> {
    post(path)
        .header("authorization", format!("Device {device_session}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn device_sign_in(host: &Host) -> String {
    let response = host
        .send(device_code_request("code-toni", ANDROID_CLIENT))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert!(set_cookie(&response).is_none());
    let json = body_json(response).await;
    assert_eq!(json["access_token"], "fixture-access-token");
    assert!(json["expires_in"].as_i64().unwrap() > 0);
    let session = json["device_session"].as_str().unwrap().to_owned();
    assert!(session.starts_with("d1."));
    assert!(!session.contains("rt-device"));
    session
}

#[tokio::test]
async fn a_native_pkce_code_becomes_a_device_session() {
    let host = host(&on(1000));
    device_sign_in(&host).await;
    let exchange = host
        .google
        .calls()
        .into_iter()
        .find(|c| c.path == "/token")
        .unwrap();
    assert_eq!(exchange.form["client_id"], ANDROID_CLIENT);
    assert_eq!(exchange.form["code_verifier"], VERIFIER);
    assert!(!exchange.form.contains_key("client_secret")); // an Android client has none
}

#[tokio::test]
async fn a_device_session_gets_tokens_with_no_origin_and_refreshes_with_its_own_client() {
    let host = host(&on(1000));
    host.google
        .expires_in
        .store(200, std::sync::atomic::Ordering::SeqCst);
    let session = device_sign_in(&host).await;

    let response = host
        .send(device_post(
            "/api/auth/token",
            &session,
            serde_json::json!({}),
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(set_cookie(&response).is_none());
    let json = body_json(response).await;
    assert!(json["access_token"].is_string());
    assert!(json["device_session"].as_str().unwrap().starts_with("d1."));

    let refresh = host
        .google
        .calls()
        .into_iter()
        .rfind(|c| c.path == "/token")
        .unwrap();
    assert_eq!(refresh.form["grant_type"], "refresh_token");
    assert_eq!(refresh.form["refresh_token"], "rt-device-toni");
    assert_eq!(refresh.form["client_id"], ANDROID_CLIENT);
    assert!(!refresh.form.contains_key("client_secret"));
}

#[tokio::test]
async fn a_device_session_and_the_cookie_are_never_taken_for_each_other() {
    let host = host(&on(1000));
    let device = device_sign_in(&host).await;
    let cookie = sign_in(&host, "code-toni").await;

    let cookie_as_device = host
        .send(device_post(
            "/api/auth/token",
            &cookie,
            serde_json::json!({}),
        ))
        .await;
    assert_eq!(cookie_as_device.status(), StatusCode::UNAUTHORIZED);
    let device_as_cookie = host
        .send(trusted(
            "/api/auth/token",
            serde_json::json!({}),
            Some(&device),
        ))
        .await;
    assert_eq!(device_as_cookie.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(device_as_cookie).await["error"], "signed_out");
}

#[tokio::test]
async fn device_logout_revokes_only_that_device() {
    let host = host(&on(1000));
    let device = device_sign_in(&host).await;
    let cookie = sign_in(&host, "code-toni").await;

    let response = host
        .send(device_post(
            "/api/auth/device/logout",
            &device,
            serde_json::json!({}),
        ))
        .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(host.google.revoke_calls(), ["rt-device-toni"]);

    let after = host
        .send(device_post(
            "/api/auth/token",
            &device,
            serde_json::json!({}),
        ))
        .await;
    assert_eq!(after.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(after).await["error"], "invalid_grant");
    // The web stays signed in.
    let web = host
        .send(trusted(
            "/api/auth/token",
            serde_json::json!({}),
            Some(&cookie),
        ))
        .await;
    assert_eq!(web.status(), StatusCode::OK);
}

fn server_auth_code_request(code: &str, client_id: &str) -> Request<Body> {
    // What Android's Authorization API path sends: the code issued to the web client, no PKCE.
    post("/api/auth/device/code")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "code": code,
                "code_verifier": "",
                "redirect_uri": "",
                "client_id": client_id,
            })
            .to_string(),
        ))
        .unwrap()
}

#[tokio::test]
async fn a_server_auth_code_becomes_a_device_session_that_refreshes_with_the_web_client() {
    let host = host(&on(1000));
    // A token this close to expiry is refreshed on the next /api/auth/token.
    host.google
        .expires_in
        .store(200, std::sync::atomic::Ordering::SeqCst);
    let response = host
        .send(server_auth_code_request("sac-toni", WEB_CLIENT))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let session = body_json(response).await["device_session"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(session.starts_with("d1."));
    let exchange = host
        .google
        .calls()
        .into_iter()
        .find(|c| c.path == "/token")
        .unwrap();
    assert_eq!(exchange.form["client_id"], WEB_CLIENT);
    assert_eq!(exchange.form["redirect_uri"], "");
    assert!(exchange.form.contains_key("client_secret"));
    assert!(!exchange.form.contains_key("code_verifier"));

    let refreshed = host
        .send(device_post(
            "/api/auth/token",
            &session,
            serde_json::json!({}),
        ))
        .await;
    assert_eq!(refreshed.status(), StatusCode::OK);
    let refresh = host
        .google
        .calls()
        .into_iter()
        .rfind(|c| c.path == "/token")
        .unwrap();
    assert_eq!(refresh.form["grant_type"], "refresh_token");
    assert_eq!(refresh.form["refresh_token"], "rt-app-toni");
    assert_eq!(refresh.form["client_id"], WEB_CLIENT);
}

#[tokio::test]
async fn a_server_auth_code_is_taken_only_for_the_web_client_and_allowed_users() {
    let host = host(&on(1000));
    let android = host
        .send(server_auth_code_request("sac-toni", ANDROID_CLIENT))
        .await;
    assert_eq!(android.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(android).await["error"], "invalid_request");

    let mallory = host
        .send(server_auth_code_request("sac-mallory", WEB_CLIENT))
        .await;
    assert_eq!(mallory.status(), StatusCode::FORBIDDEN);

    let half = host
        .send(
            post("/api/auth/device/code")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "code": "sac-toni", "code_verifier": "", "redirect_uri": ANDROID_REDIRECT,
                        "client_id": WEB_CLIENT,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(half.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn device_logout_of_a_web_client_session_forgets_it_without_revoking_the_browser_grant() {
    let host = host(&on(1000));
    let cookie = sign_in(&host, "code-toni").await;
    let response = host
        .send(server_auth_code_request("sac-toni", WEB_CLIENT))
        .await;
    let device = body_json(response).await["device_session"]
        .as_str()
        .unwrap()
        .to_owned();

    let logout = host
        .send(device_post(
            "/api/auth/device/logout",
            &device,
            serde_json::json!({}),
        ))
        .await;
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);
    assert!(host.google.revoke_calls().is_empty());
    let web = host
        .send(trusted(
            "/api/auth/token",
            serde_json::json!({}),
            Some(&cookie),
        ))
        .await;
    assert_eq!(web.status(), StatusCode::OK);
}

#[tokio::test]
async fn device_logout_without_a_device_session_is_401() {
    let host = host(&on(1000));
    let response = host
        .send(post("/api/auth/device/logout").body(Body::empty()).unwrap())
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(host.google.revoke_calls().is_empty());
}

#[tokio::test]
async fn device_code_refuses_unknown_clients_bad_input_and_users_off_the_allowlist() {
    let host = host(&on(1000));
    let unknown = host
        .send(device_code_request("code-toni", "someone-elses.apps"))
        .await;
    assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(unknown).await["error"], "unknown_client");

    let missing = host
        .send(
            post("/api/auth/device/code")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await;
    assert_eq!(missing.status(), StatusCode::BAD_REQUEST);

    let refused = host
        .send(device_code_request("code-bogus", ANDROID_CLIENT))
        .await;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(refused).await["error"], "exchange_failed");

    let mallory = host
        .send(device_code_request("code-mallory", ANDROID_CLIENT))
        .await;
    assert_eq!(mallory.status(), StatusCode::FORBIDDEN);
    assert_eq!(host.google.revoke_calls(), ["rt-device-mallory"]);

    let noref = host
        .send(device_code_request("code-noref", ANDROID_CLIENT))
        .await;
    assert_eq!(noref.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(noref).await["error"], "no_refresh_token");
}

#[tokio::test]
async fn device_routes_are_unavailable_without_a_cookie_secret() {
    let host = host(&[]);
    let response = host
        .send(device_code_request("code-toni", WEB_CLIENT))
        .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn device_code_is_rate_limited() {
    let host = host(&on(1));
    assert_eq!(
        host.send(device_code_request("code-bogus", ANDROID_CLIENT))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        host.send(device_code_request("code-bogus", ANDROID_CLIENT))
            .await
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
}

// Device pairing (ADR 20261220-52, amendment 2026-12-21).

fn json_post(path: &str, body: serde_json::Value) -> Request<Body> {
    post(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn approve_form(code: &str, session: Option<&str>, origin: Option<&str>) -> Request<Body> {
    let mut b =
        post("/api/auth/pair/approve").header("content-type", "application/x-www-form-urlencoded");
    if let Some(o) = origin {
        b = b.header("origin", o);
    }
    if let Some(s) = session {
        b = b.header("cookie", format!("tgd_session={s}"));
    }
    b.body(Body::from(format!("code={code}"))).unwrap()
}

async fn pair_start(host: &Host) -> (String, String) {
    let r = host
        .send(json_post(
            "/api/auth/pair/start",
            serde_json::json!({ "name": "Bravia" }),
        ))
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["cache-control"], "no-store");
    let j = body_json(r).await;
    let code = j["code"].as_str().unwrap().to_owned();
    assert_eq!(j["path"], format!("/pair?code={code}"));
    assert_eq!(j["expires_in"], 600);
    assert_eq!(j["interval"], 3);
    (code, j["poll_secret"].as_str().unwrap().to_owned())
}

async fn poll(host: &Host, secret: &str) -> (StatusCode, serde_json::Value) {
    let r = host
        .send(json_post(
            "/api/auth/pair/poll",
            serde_json::json!({ "poll_secret": secret }),
        ))
        .await;
    (r.status(), body_json(r).await)
}

#[tokio::test]
async fn a_signed_in_browser_pairs_a_device_that_then_signs_out_without_signing_the_browser_out() {
    let host = host(&on(1000));
    let cookie = sign_in(&host, "code-toni").await;
    let (code, secret) = pair_start(&host).await;
    assert_eq!(
        poll(&host, &secret).await,
        (StatusCode::OK, serde_json::json!({ "status": "pending" }))
    );

    let page = host
        .send(
            get(&format!("/pair?code={}", code.to_lowercase()))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(page.status(), StatusCode::OK);
    assert!(
        page.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    assert!(
        body_string(page)
            .await
            .contains(&format!("value=\"{code}\""))
    );

    let approved = host
        .send(approve_form(&code, Some(&cookie), Some("http://localhost")))
        .await;
    assert_eq!(approved.status(), StatusCode::OK);
    assert!(body_string(approved).await.contains("Bravia signs in"));

    let (status, j) = poll(&host, &secret).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(j["status"], "approved");
    assert_eq!(j["access_token"], "fixture-access-token");
    let device = j["device_session"].as_str().unwrap().to_owned();
    assert!(device.starts_with("d1.") && !device.contains("rt-toni"));
    // Collected once.
    assert_eq!(poll(&host, &secret).await.0, StatusCode::BAD_REQUEST);

    let token = host
        .send(device_post(
            "/api/auth/token",
            &device,
            serde_json::json!({}),
        ))
        .await;
    assert_eq!(token.status(), StatusCode::OK);

    let logout = host
        .send(device_post(
            "/api/auth/device/logout",
            &device,
            serde_json::json!({}),
        ))
        .await;
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);
    assert!(host.google.revoke_calls().is_empty());
    let web = host
        .send(trusted(
            "/api/auth/token",
            serde_json::json!({}),
            Some(&cookie),
        ))
        .await;
    assert_eq!(web.status(), StatusCode::OK);
}

#[tokio::test]
async fn approval_needs_the_session_cookie_and_our_own_origin() {
    let host = host(&on(1000));
    let cookie = sign_in(&host, "code-toni").await;
    let (code, secret) = pair_start(&host).await;

    let foreign = host
        .send(approve_form(
            &code,
            Some(&cookie),
            Some("https://evil.example"),
        ))
        .await;
    assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
    let no_origin = host.send(approve_form(&code, Some(&cookie), None)).await;
    assert_eq!(no_origin.status(), StatusCode::FORBIDDEN);
    let signed_out = host
        .send(approve_form(&code, None, Some("http://localhost")))
        .await;
    assert_eq!(signed_out.status(), StatusCode::UNAUTHORIZED);
    let wrong = host
        .send(approve_form(
            "BCDF-GHJK",
            Some(&cookie),
            Some("http://localhost"),
        ))
        .await;
    assert_eq!(wrong.status(), StatusCode::BAD_REQUEST);

    assert_eq!(poll(&host, &secret).await.1["status"], "pending");
}

#[tokio::test]
async fn poll_refuses_unknown_secrets_and_bad_bodies() {
    let host = host(&on(1000));
    let (status, j) = poll(&host, "nope").await;
    assert_eq!(
        (status, j["error"].as_str()),
        (StatusCode::BAD_REQUEST, Some("expired"))
    );
    let empty = host
        .send(post("/api/auth/pair/poll").body(Body::empty()).unwrap())
        .await;
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn pairing_is_unavailable_without_the_secrets() {
    let host = host(&[]);
    let r = host
        .send(json_post("/api/auth/pair/start", serde_json::json!({})))
        .await;
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
}
