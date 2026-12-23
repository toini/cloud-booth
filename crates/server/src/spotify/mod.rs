//! Spotify's sign-in and Web API (ADR 20261222-46): the person's own playlists and liked tracks, read-only.
//!
//! Spotify's developer terms shape this module: nothing Spotify sends is written to disk or cached here, only
//! access tokens are held in memory, and nothing here logs a token, a code or an answer's body. There is no
//! route that relays audio, because Spotify offers none.

pub mod endpoints;
pub mod links;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, Duration, Utc};
use http::{HeaderMap, StatusCode, header};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::StartupError;
use crate::auth::cookie::Sealer;
use crate::auth::google::cookie_secrets;
use crate::b64;
use crate::clock::SharedClock;
use crate::config::Config;
use crate::transport::{OutRequest, SharedTransport};

use self::links::Links;

const AUTHORIZE_ENDPOINT: &str = "https://accounts.spotify.com/authorize";
const TOKEN_ENDPOINT: &str = "https://accounts.spotify.com/api/token";
const API_BASE: &str = "https://api.spotify.com/v1";
/// Private playlists and liked tracks, read-only. Asking for more would break Spotify's terms (V.3).
pub const SCOPES: &str = "playlist-read-private user-library-read";
/// A refresh token ends 180 days after the sign-in; refreshing does not extend it.
pub const LIFETIME_DAYS: i64 = 180;
const REFRESH_LEAD: Duration = Duration::minutes(2);
const MAX_TOKENS: usize = 64;

struct Client {
    id: String,
    secret: String,
    redirect_uri: String,
    sealer: Sealer,
}

#[derive(Clone)]
struct Token {
    access: String,
    expires_at: DateTime<Utc>,
    /// The refresh token to use next: Spotify may replace it at any refresh, which ends the old one.
    refresh: String,
}

/// Why a request to Spotify gave nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpotifyError {
    /// The refresh token expired, was revoked or was replaced: only a new sign-in helps.
    Reconnect,
    Forbidden,
    NotFound,
    /// The developer account's quota is used up: retrying makes it worse.
    Quota,
    RateLimited(Option<u64>),
    Upstream,
}

pub struct Spotify {
    client: Option<Client>,
    authorize_endpoint: String,
    token_endpoint: String,
    api_base: String,
    transport: SharedTransport,
    clock: SharedClock,
    pub links: Links,
    /// By the SHA-256 of the refresh token a session holds.
    tokens: Mutex<HashMap<[u8; 32], Token>>,
    /// One refresh at a time: two at once with one refresh token could end each other's.
    refreshing: tokio::sync::Mutex<()>,
}

impl Spotify {
    pub fn new(
        config: &Config,
        transport: SharedTransport,
        clock: SharedClock,
    ) -> Result<Self, StartupError> {
        // Test seams, like GoogleOAuth:TokenEndpoint: elsewhere they would send the client secret and every
        // Spotify token somewhere else.
        let seam = |key: &str, default: &str| -> Result<String, StartupError> {
            match config.get_nonempty(key) {
                Some(_) if !config.is_development() => Err(StartupError(format!(
                    "{key} is a test seam and must not be set outside Development"
                ))),
                Some(url) => Ok(url.trim_end_matches('/').to_owned()),
                None => Ok(default.to_owned()),
            }
        };
        let setting = |key: &str| {
            config
                .get(key)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        let sealer = cookie_secrets(config).and_then(|(c, p)| Sealer::spotify(&c, &p).ok());
        let client = match (
            setting("Spotify:ClientId"),
            setting("Spotify:ClientSecret"),
            setting("Spotify:RedirectUri"),
            sealer,
        ) {
            (Some(id), Some(secret), Some(redirect_uri), Some(sealer)) => Some(Client {
                id,
                secret,
                redirect_uri,
                sealer,
            }),
            (None, None, None, _) => None,
            _ => {
                tracing::warn!(
                    "Spotify stays off: it needs Spotify:ClientId, :ClientSecret, :RedirectUri and AuthSession:CookieSecret"
                );
                None
            }
        };
        Ok(Self {
            client,
            authorize_endpoint: seam("Spotify:AuthorizeEndpoint", AUTHORIZE_ENDPOINT)?,
            token_endpoint: seam("Spotify:TokenEndpoint", TOKEN_ENDPOINT)?,
            api_base: seam("Spotify:ApiBase", API_BASE)?,
            transport,
            links: Links::new(clock.clone()),
            clock,
            tokens: Mutex::new(HashMap::new()),
            refreshing: tokio::sync::Mutex::new(()),
        })
    }

    #[must_use]
    pub fn is_available(&self) -> bool {
        self.client.is_some()
    }

    fn sealer(&self) -> Option<&Sealer> {
        self.client.as_ref().map(|c| &c.sealer)
    }

    /// Spotify's sign-in page for a link. It always shows its dialog: an account that said yes before must
    /// not be connected by merely opening a URL.
    fn authorize_url(&self, state: &str) -> Option<String> {
        let client = self.client.as_ref()?;
        let query = form_urlencoded::Serializer::new(String::new())
            .extend_pairs([
                ("response_type", "code"),
                ("client_id", &client.id),
                ("scope", SCOPES),
                ("redirect_uri", &client.redirect_uri),
                ("state", state),
                ("show_dialog", "true"),
            ])
            .finish();
        Some(format!("{}?{query}", self.authorize_endpoint))
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<[u8; 32], Token>> {
        self.tokens.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn remember(&self, held: &str, token: &Token) {
        let mut tokens = self.lock();
        let now = self.clock.now();
        tokens.retain(|_, t| t.expires_at + Duration::days(1) > now);
        if tokens.len() >= MAX_TOKENS {
            tokens.clear();
        }
        // A page still holding a replaced refresh token, however old, finds the newest one here.
        let replaced = tokens.get(&hash(held)).map(|t| t.refresh.clone());
        for t in tokens.values_mut() {
            if Some(&t.refresh) == replaced.as_ref() {
                *t = token.clone();
            }
        }
        for key in [held, &token.refresh] {
            tokens.insert(hash(key), token.clone());
        }
    }

    /// Drops what is held in memory for a session.
    pub fn forget(&self, refresh_token: &str) {
        let mut tokens = self.lock();
        if let Some(gone) = tokens.remove(&hash(refresh_token)) {
            tokens.retain(|_, t| t.refresh != gone.refresh);
        }
    }

    /// Trades a sign-in's code for the refresh token.
    async fn exchange(&self, code: &str) -> Result<String, SpotifyError> {
        let client = self.client.as_ref().ok_or(SpotifyError::Upstream)?;
        let (access, expires_at, refresh) = self
            .post_token(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", &client.redirect_uri),
            ])
            .await?;
        let refresh = refresh.ok_or(SpotifyError::Upstream)?;
        let token = Token {
            access,
            expires_at,
            refresh: refresh.clone(),
        };
        self.remember(&refresh, &token);
        Ok(refresh)
    }

    fn cached(&self, refresh_token: &str, rejected: Option<&str>) -> Option<Token> {
        self.lock()
            .get(&hash(refresh_token))
            .filter(|t| t.expires_at - self.clock.now() > REFRESH_LEAD)
            .filter(|t| rejected != Some(t.access.as_str()))
            .cloned()
    }

    /// A usable token. `rejected`: the access token Spotify just refused.
    async fn token(
        self: &Arc<Self>,
        refresh_token: &str,
        rejected: Option<&str>,
    ) -> Result<Token, SpotifyError> {
        if let Some(t) = self.cached(refresh_token, rejected) {
            return Ok(t);
        }
        // A task of its own: a page that goes away mid-refresh must not lose a replaced refresh token.
        let this = Arc::clone(self);
        let (held, rejected) = (refresh_token.to_owned(), rejected.map(str::to_owned));
        tokio::spawn(async move { this.refresh(&held, rejected.as_deref()).await })
            .await
            .unwrap_or(Err(SpotifyError::Upstream))
    }

    async fn refresh(&self, held: &str, rejected: Option<&str>) -> Result<Token, SpotifyError> {
        let _one = self.refreshing.lock().await;
        if let Some(t) = self.cached(held, rejected) {
            return Ok(t);
        }
        let current = self
            .lock()
            .get(&hash(held))
            .map_or_else(|| held.to_owned(), |t| t.refresh.clone());
        match self
            .post_token(&[("grant_type", "refresh_token"), ("refresh_token", &current)])
            .await
        {
            Ok((access, expires_at, replaced)) => {
                let token = Token {
                    access,
                    expires_at,
                    refresh: replaced.unwrap_or(current),
                };
                self.remember(held, &token);
                Ok(token)
            }
            Err(e) => {
                if e == SpotifyError::Reconnect {
                    self.forget(held);
                }
                Err(e)
            }
        }
    }

    async fn post_token(
        &self,
        form: &[(&str, &str)],
    ) -> Result<(String, DateTime<Utc>, Option<String>), SpotifyError> {
        let client = self.client.as_ref().ok_or(SpotifyError::Upstream)?;
        let basic = b64::standard(format!("{}:{}", client.id, client.secret).as_bytes());
        let request = OutRequest::form(&self.token_endpoint, form.iter().copied())
            .header(header::AUTHORIZATION, &format!("Basic {basic}"));
        let (status, _, body) = self.send(request).await?;
        if !status.is_success() {
            // Only the error code: a description can echo the request.
            let error = body["error"].as_str().unwrap_or("unknown");
            tracing::info!(
                status = status.as_u16(),
                error,
                "Spotify's token endpoint refused"
            );
            return Err(if error == "invalid_grant" {
                SpotifyError::Reconnect
            } else {
                SpotifyError::Upstream
            });
        }
        let text = |name: &str| {
            body[name]
                .as_str()
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        let access = text("access_token").ok_or(SpotifyError::Upstream)?;
        let seconds = body["expires_in"]
            .as_i64()
            .filter(|s| (1..=86_400).contains(s))
            .unwrap_or(3600);
        Ok((
            access,
            self.clock.now() + Duration::seconds(seconds),
            text("refresh_token"),
        ))
    }

    /// GETs a Web API path. Also the refresh token the session must hold from now on.
    async fn get(
        self: &Arc<Self>,
        refresh_token: &str,
        path: &str,
    ) -> Result<(Value, String), SpotifyError> {
        let mut token = self.token(refresh_token, None).await?;
        let mut retried = false;
        loop {
            let request = OutRequest::get(format!("{}{path}", self.api_base))
                .header(header::AUTHORIZATION, &format!("Bearer {}", token.access));
            let (status, headers, body) = self.send(request).await?;
            if status == StatusCode::UNAUTHORIZED && !retried {
                retried = true;
                token = self.token(refresh_token, Some(&token.access)).await?;
                continue;
            }
            if status.is_success() {
                return Ok((body, token.refresh));
            }
            tracing::info!(status = status.as_u16(), "Spotify's Web API refused");
            return Err(refusal(status, &headers, &body));
        }
    }

    async fn send(
        &self,
        request: OutRequest,
    ) -> Result<(StatusCode, HeaderMap, Value), SpotifyError> {
        let response = self.transport.send(request).await.map_err(|e| {
            tracing::warn!(error = %e, "Spotify did not answer");
            SpotifyError::Upstream
        })?;
        let (status, headers) = (response.status, response.headers.clone());
        let text = response.text().await.map_err(|_| SpotifyError::Upstream)?;
        let body = serde_json::from_str(&text).unwrap_or(Value::Null);
        Ok((status, headers, body))
    }
}

fn refusal(status: StatusCode, headers: &HeaderMap, body: &Value) -> SpotifyError {
    match status {
        StatusCode::UNAUTHORIZED => SpotifyError::Reconnect,
        StatusCode::FORBIDDEN => SpotifyError::Forbidden,
        StatusCode::NOT_FOUND => SpotifyError::NotFound,
        StatusCode::TOO_MANY_REQUESTS => {
            let reason = body["reason"].as_str().or(body["error"]["reason"].as_str());
            if reason == Some("QUOTA_EXCEEDED") {
                SpotifyError::Quota
            } else {
                SpotifyError::RateLimited(
                    headers
                        .get(header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.parse().ok()),
                )
            }
        }
        _ => SpotifyError::Upstream,
    }
}

fn hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}
