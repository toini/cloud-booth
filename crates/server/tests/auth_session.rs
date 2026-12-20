//! Refreshing, caching and the allowlist behind `/api/auth/token`, and the feature flag
//! (`AuthSessionTests.cs`: `SessionTokensTests`, `GoogleOAuthConfigTests`). The sealed cookie's own
//! tests, including the C# vectors, are next to the code in `auth/cookie.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use chrono::Duration;
use common::*;
use server::auth::google::{
    DEFAULT_REVOKE_ENDPOINT, DEFAULT_TOKEN_ENDPOINT, GoogleOAuth, GrantStatus,
};
use server::auth::identity::RemoteAuth;
use server::auth::tokens::{SessionTokens, TokenStatus};
use server::clock::ManualClock;
use server::config::Config;
use tokio::sync::Semaphore;

fn services(
    environment: &str,
    extra: &[(&str, Option<&str>)],
) -> (
    Arc<FakeGoogle>,
    Result<GoogleOAuth, String>,
    Result<RemoteAuth, String>,
) {
    let fake = FakeGoogle::new();
    let mut config = Config::from_pairs([
        ("GoogleOAuth:ClientSecret", CLIENT_SECRET),
        ("AuthSession:CookieSecret", COOKIE_SECRET),
        ("RemoteAuth:FakeUsers", FAKE_USERS),
        ("RemoteAuth:AllowedUsers", "toni"),
        ("ASPNETCORE_ENVIRONMENT", environment),
    ]);
    for (k, v) in extra {
        match v {
            Some(v) => config.set(k, *v),
            None => config.remove(k),
        }
    }
    let google = GoogleOAuth::new(&config, fake.clone()).map_err(|e| e.to_string());
    let identity = RemoteAuth::new(&config, fake.clone()).map_err(|e| e.to_string());
    (fake, google, identity)
}

struct Fixture {
    google: Arc<FakeGoogle>,
    clock: Arc<ManualClock>,
    tokens: SessionTokens,
}

fn tokens() -> Fixture {
    let (fake, google, identity) = services("Development", &[]);
    let clock = manual_clock(2026, 11, 1, 12);
    let tokens = SessionTokens::new(
        Arc::new(google.unwrap()),
        Arc::new(identity.unwrap()),
        clock.clone(),
    );
    Fixture {
        google: fake,
        clock,
        tokens,
    }
}

#[tokio::test]
async fn a_seeded_token_is_served_from_the_cache_without_calling_google() {
    let f = tokens();
    f.tokens.seed("rt-toni", "fixture-access-token", 3600);
    let result = f.tokens.get("rt-toni", None, false).await;
    assert_eq!(result.status, TokenStatus::Ok);
    assert_eq!(result.access_token.as_deref(), Some("fixture-access-token"));
    assert_eq!(result.expires_in, 3600);
    assert_eq!(f.google.count("refresh_token"), 0);
}

#[tokio::test]
async fn refreshes_once_the_cached_token_is_inside_the_lead_and_never_before() {
    let f = tokens();
    f.tokens.seed("rt-toni", "fixture-access-token", 3600);

    f.clock.advance(Duration::minutes(54)); // 6 min left: still cached
    assert_eq!(
        f.tokens
            .get("rt-toni", None, false)
            .await
            .access_token
            .as_deref(),
        Some("fixture-access-token")
    );
    assert_eq!(f.google.count("refresh_token"), 0);

    f.clock.advance(Duration::minutes(2)); // 4 min left: what auth.js asks at
    let renewed = f.tokens.get("rt-toni", None, false).await;
    assert_eq!(f.google.count("refresh_token"), 1);
    assert_eq!(renewed.status, TokenStatus::Ok);
    assert_eq!(renewed.expires_in, 3600);
}

#[tokio::test]
async fn an_empty_cache_after_a_restart_refreshes() {
    let f = tokens();
    assert_eq!(
        f.tokens.get("rt-toni", None, false).await.status,
        TokenStatus::Ok
    );
    assert_eq!(f.google.count("refresh_token"), 1);
}

#[tokio::test]
async fn invalid_grant_is_reported_and_nothing_stays_cached() {
    let f = tokens();
    f.tokens.seed("rt-toni", "fixture-access-token", 100); // already inside the lead
    f.google.revoke("rt-toni");
    assert_eq!(
        f.tokens.get("rt-toni", None, false).await.status,
        TokenStatus::InvalidGrant
    );
    // Not a cached answer: a second request asks Google again.
    assert_eq!(
        f.tokens.get("rt-toni", None, false).await.status,
        TokenStatus::InvalidGrant
    );
    assert_eq!(f.google.count("refresh_token"), 2);
}

#[tokio::test]
async fn force_bypasses_the_cache_but_not_twice_within_the_debounce() {
    let f = tokens();
    f.tokens.seed("rt-toni", "fixture-access-token", 3600);
    f.clock.advance(Duration::minutes(1));
    f.tokens.get("rt-toni", None, true).await;
    assert_eq!(f.google.count("refresh_token"), 1);

    // A burst of 401s from the waveform sampler: one refresh, not one each.
    f.clock.advance(Duration::seconds(5));
    f.tokens.get("rt-toni", None, true).await;
    assert_eq!(f.google.count("refresh_token"), 1);
}

#[tokio::test]
async fn concurrent_requests_share_one_refresh() {
    let f = tokens();
    let gate = Arc::new(Semaphore::new(0));
    *f.google.gate.lock().unwrap() = Some(gate.clone());
    let tokens = Arc::new(f.tokens);
    let all: Vec<_> = (0..5)
        .map(|_| {
            let t = tokens.clone();
            tokio::spawn(async move { t.get("rt-toni", None, false).await })
        })
        .collect();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    gate.add_permits(100);
    let mut results = Vec::new();
    for handle in all {
        results.push(handle.await.unwrap());
    }
    assert_eq!(f.google.count("refresh_token"), 1);
    assert!(results.iter().all(|r| r.status == TokenStatus::Ok));
    let distinct: std::collections::HashSet<_> =
        results.iter().map(|r| r.access_token.clone()).collect();
    assert_eq!(distinct.len(), 1);
}

#[tokio::test]
async fn the_allowlist_is_checked_on_every_token_served() {
    let f = tokens();
    // A refresh token whose access tokens belong to a user not on the list.
    f.tokens.seed("rt-mallory", "other-user-token", 3600);
    assert_eq!(
        f.tokens.get("rt-mallory", None, false).await.status,
        TokenStatus::NotAllowed
    );
}

#[tokio::test]
async fn google_down_serves_a_cached_token_that_still_works_and_fails_without_one() {
    let f = tokens();
    f.tokens.seed("rt-toni", "fixture-access-token", 200);
    f.google.down.store(true, Ordering::SeqCst);
    let result = f.tokens.get("rt-toni", None, false).await;
    assert_eq!(result.status, TokenStatus::Ok);
    assert_eq!(result.access_token.as_deref(), Some("fixture-access-token"));

    f.clock.advance(Duration::minutes(4));
    assert_eq!(
        f.tokens.get("rt-toni", None, false).await.status,
        TokenStatus::Failed
    );
}

// --- GoogleOAuthConfigTests ---

#[test]
fn on_with_both_secrets() {
    assert!(services("Development", &[]).1.unwrap().is_available());
}

#[test]
fn off_without_the_client_secret() {
    assert!(
        !services("Development", &[("GoogleOAuth:ClientSecret", None)])
            .1
            .unwrap()
            .is_available()
    );
}

#[test]
fn off_without_a_cookie_secret_or_with_a_short_one() {
    assert!(
        !services("Development", &[("AuthSession:CookieSecret", None)])
            .1
            .unwrap()
            .is_available()
    );
    assert!(
        !services(
            "Development",
            &[("AuthSession:CookieSecret", Some("short"))]
        )
        .1
        .unwrap()
        .is_available()
    );
}

#[test]
fn a_fake_token_endpoint_is_refused_outside_development() {
    let (_, google, _) = services(
        "Production",
        &[(
            "GoogleOAuth:TokenEndpoint",
            Some("http://localhost:1/token"),
        )],
    );
    assert!(google.err().unwrap().contains("test seam"));
}

#[test]
fn production_uses_googles_endpoints() {
    let (_, google, _) = services("Production", &[("RemoteAuth:FakeUsers", None)]);
    let google = google.unwrap();
    assert_eq!(google.token_endpoint, DEFAULT_TOKEN_ENDPOINT);
    assert_eq!(google.revoke_endpoint, DEFAULT_REVOKE_ENDPOINT);
}

#[test]
fn fake_users_outside_development_refuse_to_start() {
    let (_, _, identity) = services("Production", &[]);
    assert!(identity.err().unwrap().contains("test seam"));
}

#[test]
fn development_accepts_the_endpoint_seam_from_double_underscore_env_names() {
    let config = Config::from_pairs([
        ("ASPNETCORE_ENVIRONMENT", "Development"),
        ("GoogleOAuth__TokenEndpoint", "http://localhost:5382/token"),
        (
            "GoogleOAuth__RevokeEndpoint",
            "http://localhost:5382/revoke",
        ),
    ]);
    let google = GoogleOAuth::new(&config, FakeGoogle::new()).unwrap();
    assert_eq!(google.token_endpoint, "http://localhost:5382/token");
    assert_eq!(google.revoke_endpoint, "http://localhost:5382/revoke");
}

#[tokio::test]
async fn refresh_maps_invalid_grant_and_sends_the_client_secret() {
    let (fake, google, _) = services("Development", &[]);
    fake.revoke("rt-toni");
    let grant = google.unwrap().refresh("rt-toni", None).await;
    assert_eq!(grant.status, GrantStatus::InvalidGrant);
    let calls = fake.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].form["client_secret"], CLIENT_SECRET);
    assert_eq!(calls[0].form["client_id"], WEB_CLIENT);
}
