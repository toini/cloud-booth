//! Cast tickets end to end in the router (`CastEndpoints.cs`, ADR 20261018-63): mint, stream through
//! `/api/proxy/cast/{fileId}?ticket=`, renew, revoke.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::*;

fn page_post(
    path: &str,
    body: serde_json::Value,
    token: Option<&str>,
    origin: &str,
) -> Request<Body> {
    let mut b = post(path)
        .header("content-type", "application/json")
        .header("origin", origin);
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    b.body(Body::from(body.to_string())).unwrap()
}

fn in_an_hour_ms() -> i64 {
    (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp_millis()
}

async fn mint(host: &Host, file: &str) -> serde_json::Value {
    let r = host
        .send(page_post(
            "/api/cast/tickets",
            serde_json::json!({ "fileId": file, "tokenExpiresAt": in_an_hour_ms() }),
            Some("page-token"),
            "http://localhost",
        ))
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    body_json(r).await
}

fn cast_get(file: &str, ticket: &str) -> Request<Body> {
    get(&format!("/api/proxy/cast/{file}?ticket={ticket}"))
        .body(Body::empty())
        .unwrap()
}

#[tokio::test]
async fn a_minted_ticket_streams_its_file_with_the_senders_token() {
    let host = host(&on(1000));
    let minted = mint(&host, "file-1").await;
    let ticket = minted["ticket"].as_str().unwrap();
    assert!(minted["renewKey"].is_string());
    assert!(minted["expiresAt"].as_i64().unwrap() > chrono::Utc::now().timestamp_millis());

    let r = host.send(cast_get("file-1", ticket)).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(
        host.google.drive_authorizations(),
        [Some("Bearer page-token".to_owned())]
    );

    // Bound to its file.
    assert_eq!(
        host.send(cast_get("file-2", ticket)).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        host.send(cast_get("file-1", "forged.ticket"))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn minting_needs_our_origin_a_bearer_and_a_body() {
    let host = host(&on(1000));
    let body = serde_json::json!({ "fileId": "file-1", "tokenExpiresAt": in_an_hour_ms() });
    let evil = host
        .send(page_post(
            "/api/cast/tickets",
            body.clone(),
            Some("t"),
            "https://evil.example",
        ))
        .await;
    assert_eq!(evil.status(), StatusCode::FORBIDDEN);
    let no_bearer = host
        .send(page_post(
            "/api/cast/tickets",
            body,
            None,
            "http://localhost",
        ))
        .await;
    assert_eq!(no_bearer.status(), StatusCode::UNAUTHORIZED);
    let empty = host
        .send(
            post("/api/cast/tickets")
                .header("origin", "http://localhost")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);
    let text = host
        .send(
            post("/api/cast/tickets")
                .header("origin", "http://localhost")
                .header("content-type", "text/plain")
                .body(Body::from("x"))
                .unwrap(),
        )
        .await;
    assert_eq!(text.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[tokio::test]
async fn renew_swaps_the_token_and_revoke_ends_the_grant() {
    let host = host(&on(1000));
    let minted = mint(&host, "file-1").await;
    let ticket = minted["ticket"].as_str().unwrap();
    let renew_key = minted["renewKey"].as_str().unwrap();

    let renewed = host
        .send(page_post(
            "/api/cast/tickets/renew",
            serde_json::json!({ "ticket": ticket, "renewKey": renew_key, "tokenExpiresAt": in_an_hour_ms() }),
            Some("fresh-token"),
            "http://localhost",
        ))
        .await;
    assert_eq!(renewed.status(), StatusCode::NO_CONTENT);
    host.send(cast_get("file-1", ticket)).await;
    assert_eq!(
        host.google.drive_authorizations(),
        [Some("Bearer fresh-token".to_owned())]
    );

    let wrong_key = host
        .send(page_post(
            "/api/cast/tickets/renew",
            serde_json::json!({ "ticket": ticket, "renewKey": "nope", "tokenExpiresAt": in_an_hour_ms() }),
            Some("t"),
            "http://localhost",
        ))
        .await;
    assert_eq!(wrong_key.status(), StatusCode::FORBIDDEN);

    let revoked = host
        .send(page_post(
            "/api/cast/tickets/revoke",
            serde_json::json!({ "ticket": ticket, "renewKey": renew_key }),
            None,
            "http://localhost",
        ))
        .await;
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    let after = host.send(cast_get("file-1", ticket)).await;
    assert_eq!(after.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(after.headers()["x-cast-ticket"], "no-token");
}
