//! Access tokens minted from session refresh tokens, held in memory (`SessionTokens.cs`,
//! ADR 20261101-38 §4). Keyed by the refresh token's SHA-256, so the token itself is never a map key
//! or in a log. A cached token is handed out until it has less than [`REFRESH_LEAD`] left; then one
//! caller refreshes and every concurrent caller waits for that same refresh (single flight). Every
//! token handed out passes [`RemoteAuth::identify`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, Duration, Utc};
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use sha2::{Digest, Sha256};

use super::google::{GoogleOAuth, Grant, GrantStatus};
use super::identity::RemoteAuth;
use crate::clock::SharedClock;

/// Refresh once a cached token has less than this left.
pub const REFRESH_LEAD: Duration = Duration::minutes(5);
/// A forced refresh within this of the last one reuses it.
pub const FORCE_DEBOUNCE: Duration = Duration::seconds(30);
/// One user, a few devices; this only bounds a flood.
const MAX_ENTRIES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenStatus {
    Ok,
    InvalidGrant,
    NotAllowed,
    Failed,
}

#[derive(Debug, Clone)]
pub struct TokenResult {
    pub status: TokenStatus,
    pub access_token: Option<String>,
    pub expires_in: i64,
}

impl TokenResult {
    fn of(status: TokenStatus) -> Self {
        Self {
            status,
            access_token: None,
            expires_in: 0,
        }
    }
}

#[derive(Debug, Clone)]
struct Entry {
    access_token: String,
    expires_at: DateTime<Utc>,
    obtained_at: DateTime<Utc>,
}

type Flight = Shared<BoxFuture<'static, Grant>>;

pub struct SessionTokens {
    google: Arc<GoogleOAuth>,
    identity: Arc<RemoteAuth>,
    clock: SharedClock,
    cache: Arc<Mutex<HashMap<String, Entry>>>,
    inflight: Mutex<HashMap<String, Flight>>,
}

impl SessionTokens {
    #[must_use]
    pub fn new(google: Arc<GoogleOAuth>, identity: Arc<RemoteAuth>, clock: SharedClock) -> Self {
        Self {
            google,
            identity,
            clock,
            cache: Arc::new(Mutex::new(HashMap::new())),
            inflight: Mutex::new(HashMap::new()),
        }
    }

    /// Caches the access token from a code exchange, so the first request needs no refresh.
    pub fn seed(&self, refresh_token: &str, access_token: &str, expires_in: i64) {
        let now = self.clock.now();
        let mut cache = lock(&self.cache);
        cache.insert(
            key(refresh_token),
            Entry {
                access_token: access_token.to_owned(),
                expires_at: now + Duration::seconds(expires_in),
                obtained_at: now,
            },
        );
        sweep(&mut cache, now);
    }

    pub fn forget(&self, refresh_token: &str) {
        lock(&self.cache).remove(&key(refresh_token));
    }

    /// A usable access token. `force`: Drive just refused the cached one. `client_id`: the OAuth
    /// client of a device session's refresh token (`None` for the web client).
    pub async fn get(
        &self,
        refresh_token: &str,
        client_id: Option<&str>,
        force: bool,
    ) -> TokenResult {
        let key = key(refresh_token);
        let now = self.clock.now();
        let cached = lock(&self.cache).get(&key).cloned();
        if let Some(entry) = cached
            && entry.expires_at - now > REFRESH_LEAD
            && !(force && now - entry.obtained_at > FORCE_DEBOUNCE)
        {
            return self.checked(&entry).await;
        }

        let flight = {
            let mut inflight = lock(&self.inflight);
            inflight
                .entry(key.clone())
                .or_insert_with(|| self.start_refresh(key.clone(), refresh_token, client_id))
                .clone()
        };
        let grant = flight.clone().await;
        {
            let mut inflight = lock(&self.inflight);
            if inflight.get(&key).is_some_and(|f| f.ptr_eq(&flight)) {
                inflight.remove(&key);
            }
        }

        let current = lock(&self.cache).get(&key).cloned();
        match grant.status {
            GrantStatus::Ok => match current {
                Some(fresh) => self.checked(&fresh).await,
                None => TokenResult::of(TokenStatus::Failed),
            },
            GrantStatus::InvalidGrant => TokenResult::of(TokenStatus::InvalidGrant),
            GrantStatus::Failed => {
                // Google is down or slow: a cached token that still works beats none.
                match current {
                    Some(stale) if stale.expires_at > self.clock.now() => {
                        self.checked(&stale).await
                    }
                    _ => TokenResult::of(TokenStatus::Failed),
                }
            }
        }
    }

    // Spawned, so it is not tied to any one caller's cancellation: the others share it.
    fn start_refresh(&self, key: String, refresh_token: &str, client_id: Option<&str>) -> Flight {
        let google = self.google.clone();
        let cache = self.cache.clone();
        let clock = self.clock.clone();
        let refresh_token = refresh_token.to_owned();
        let client_id = client_id.map(str::to_owned);
        let task = tokio::spawn(async move {
            let grant = match tokio::time::timeout(
                std::time::Duration::from_secs(15),
                google.refresh(&refresh_token, client_id.as_deref()),
            )
            .await
            {
                Ok(grant) => grant,
                Err(_) => Grant::failed("timeout"),
            };
            let now = clock.now();
            let mut cache = lock(&cache);
            match (&grant.status, &grant.access_token) {
                (GrantStatus::Ok, Some(access)) => {
                    cache.insert(
                        key,
                        Entry {
                            access_token: access.clone(),
                            expires_at: now + Duration::seconds(grant.expires_in),
                            obtained_at: now,
                        },
                    );
                    sweep(&mut cache, now);
                }
                (GrantStatus::InvalidGrant, _) => {
                    cache.remove(&key);
                    tracing::info!(
                        session = &key[..8],
                        "Session refresh token is no longer valid (invalid_grant)"
                    );
                }
                _ => {}
            }
            grant
        });
        async move {
            task.await
                .unwrap_or_else(|_| Grant::failed("refresh task failed"))
        }
        .boxed()
        .shared()
    }

    async fn checked(&self, entry: &Entry) -> TokenResult {
        if self.identity.identify(&entry.access_token).await.is_none() {
            return TokenResult::of(TokenStatus::NotAllowed);
        }
        TokenResult {
            status: TokenStatus::Ok,
            access_token: Some(entry.access_token.clone()),
            expires_in: (entry.expires_at - self.clock.now()).num_seconds().max(0),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn sweep(cache: &mut HashMap<String, Entry>, now: DateTime<Utc>) {
    cache.retain(|_, e| e.expires_at > now);
    let excess = cache.len().saturating_sub(MAX_ENTRIES);
    if excess == 0 {
        return;
    }
    let mut by_age: Vec<(String, DateTime<Utc>)> = cache
        .iter()
        .map(|(k, e)| (k.clone(), e.obtained_at))
        .collect();
    by_age.sort_by_key(|(_, at)| *at);
    for (k, _) in by_age.into_iter().take(excess) {
        cache.remove(&k);
    }
}

fn key(refresh_token: &str) -> String {
    hex::encode(Sha256::digest(refresh_token.as_bytes()))
}
