//! Spotify's sign-in and Web API (ADR 20261222-46): the person's own playlists and liked tracks, read-only.
//!
//! A person connects once: the connection belongs to the Google account and is kept sealed in [`store`].
//!
//! Spotify's developer terms shape this module: no list Spotify sends is stored or cached here, access tokens are
//! held in memory only, and nothing here logs a token, a code or an answer's body. There is no route that relays
//! audio, because Spotify offers none.

pub mod endpoints;
pub mod links;
pub mod store;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, Duration, Utc};
use http::{HeaderMap, StatusCode, header};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::StartupError;
use crate::auth::cookie::{Payload, Sealer};
use crate::auth::google::cookie_secrets;
use crate::auth::identity::ticket_secret;
use crate::b64;
use crate::clock::SharedClock;
use crate::config::Config;
use crate::transport::{OutRequest, SharedTransport};

use self::links::Links;
use self::store::{Content, Replacing, Store, StoreError};

const AUTHORIZE_ENDPOINT: &str = "https://accounts.spotify.com/authorize";
const TOKEN_ENDPOINT: &str = "https://accounts.spotify.com/api/token";
const API_BASE: &str = "https://api.spotify.com/v1";
/// Private playlists and liked tracks, read-only. Asking for more would break Spotify's terms (V.3).
pub const SCOPES: &str = "playlist-read-private user-library-read";
/// A refresh token ends 180 days after the sign-in; refreshing does not extend it.
pub const LIFETIME_DAYS: i64 = 180;
const REFRESH_LEAD: Duration = Duration::minutes(2);
const MAX_TOKENS: usize = 64;
/// How often a write that lost to another one is tried again.
const ATTEMPTS: usize = 4;

struct Client {
    id: String,
    secret: String,
    redirect_uri: String,
    /// Seals what [`Store`] keeps.
    sealer: Sealer,
    /// Opens the sessions browsers and the app held before 2026-12-26.
    device_sealer: Sealer,
    store: Store,
}

/// A person's connection, as the store has it.
#[derive(Debug, Clone)]
pub struct Connection {
    payload: Payload,
    version: String,
}

impl Connection {
    #[must_use]
    pub fn expires_at(&self) -> i64 {
        expires_at(&self.payload)
    }
}

/// When Spotify ends a grant (Unix seconds).
fn expires_at(payload: &Payload) -> i64 {
    payload.issued_at + LIFETIME_DAYS * 86_400
}

#[derive(Clone)]
struct Token {
    access: String,
    expires_at: DateTime<Utc>,
    /// The refresh token to use next: Spotify may replace it at any refresh, which ends the old one. Differs
    /// from the stored one only until the store has it.
    refresh: String,
}

/// Why a request to Spotify gave nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpotifyError {
    /// This Google account has no connection.
    NotConnected,
    /// The grant expired or was revoked: only a new sign-in helps.
    Reconnect,
    /// The store did not answer, so nobody knows whether there is a connection.
    Store,
    Forbidden,
    NotFound,
    /// The developer account's quota is used up: retrying makes it worse.
    Quota,
    RateLimited(Option<u64>),
    Upstream,
}

impl From<StoreError> for SpotifyError {
    fn from(_: StoreError) -> Self {
        Self::Store
    }
}

pub struct Spotify {
    client: Option<Client>,
    authorize_endpoint: String,
    token_endpoint: String,
    api_base: String,
    transport: SharedTransport,
    clock: SharedClock,
    pub links: Links,
    /// By the SHA-256 of the stored refresh token.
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
        let sealers = cookie_secrets(config).and_then(|(c, p)| {
            // Without it the server names people by a random key of its own, and finds no connection after a restart.
            ticket_secret(config)?;
            Some((
                Sealer::spotify(&c, &p).ok()?,
                Sealer::spotify_device(&c, &p).ok()?,
            ))
        });
        let store_endpoint = config
            .get_nonempty("Spotify:StoreEndpoint")
            .map(|_| seam("Spotify:StoreEndpoint", ""))
            .transpose()?;
        let client = match (
            setting("Spotify:ClientId"),
            setting("Spotify:ClientSecret"),
            setting("Spotify:RedirectUri"),
            setting("Spotify:StoreDatabase"),
            sealers,
        ) {
            (
                Some(id),
                Some(secret),
                Some(redirect_uri),
                Some(database),
                Some((sealer, device_sealer)),
            ) => Some(Client {
                id,
                secret,
                redirect_uri,
                sealer,
                device_sealer,
                store: Store::new(
                    &database,
                    store_endpoint.as_deref(),
                    transport.clone(),
                    clock.clone(),
                ),
            }),
            (None, None, None, _, _) => None,
            _ => {
                tracing::warn!(
                    "Spotify stays off: it needs Spotify:ClientId, :ClientSecret, :RedirectUri, :StoreDatabase, AuthSession:CookieSecret and RemoteAuth:TicketSecret"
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

    fn client(&self) -> Result<&Client, SpotifyError> {
        self.client.as_ref().ok_or(SpotifyError::Upstream)
    }

    /// Reads the store once and logs whether it answered, so a new revision shows it before it gets traffic.
    pub async fn check_store(&self) {
        if let Some(client) = &self.client
            && client.store.get("startup-check").await.is_ok()
        {
            tracing::info!("The connection store answers");
        }
    }

    /// A session a browser or the app held before connections belonged to the person, opened: it must be this
    /// Google account's and unexpired.
    fn device_session(&self, raw: &str, user: &str) -> Option<Payload> {
        let payload = self.client.as_ref()?.device_sealer.unprotect(Some(raw))?;
        (payload.user.as_deref() == Some(user) && self.is_current(&payload)).then_some(payload)
    }

    fn is_current(&self, payload: &Payload) -> bool {
        expires_at(payload) > self.clock.now().timestamp()
    }

    /// The connection of the Google account `user`. `carried` is a session that device still held: it becomes the
    /// person's connection, unless there is one or one ended after it was made.
    pub async fn connection(
        &self,
        user: &str,
        carried: Option<&Payload>,
    ) -> Result<Option<Connection>, SpotifyError> {
        let client = self.client()?;
        for _ in 0..ATTEMPTS {
            let document = client.store.get(user).await?;
            let replacing = document
                .as_ref()
                .map_or(Replacing::Nothing, |d| Replacing::Version(&d.version));
            let mut ended = None;
            let payload = match document.as_ref().and_then(|d| d.content.as_ref()) {
                Some(Content::Sealed(sealed)) => {
                    let payload = client
                        .sealer
                        .unprotect(Some(sealed))
                        .filter(|p| p.user.as_deref() == Some(user) && self.is_current(p));
                    if let (Some(payload), Some(d)) = (&payload, &document)
                        && !client.sealer.is_stale(sealed)
                    {
                        return Ok(Some(Connection {
                            payload: payload.clone(),
                            version: d.version.clone(),
                        }));
                    }
                    // Sealed under an older key: sealed again below.
                    payload
                }
                Some(Content::Ended(at)) => {
                    ended = Some(*at);
                    None
                }
                None => None,
            };
            let Some(payload) = payload.or_else(|| {
                carried
                    .filter(|p| ended.is_none_or(|at| p.issued_at > at))
                    .cloned()
            }) else {
                return Ok(None);
            };
            match self.save(client, user, &payload, replacing).await {
                Ok(version) => return Ok(Some(Connection { payload, version })),
                Err(StoreError::Conflict) => {}
                Err(StoreError::Unavailable) => return Err(SpotifyError::Store),
            }
        }
        Err(SpotifyError::Store)
    }

    async fn save(
        &self,
        client: &Client,
        user: &str,
        payload: &Payload,
        replacing: Replacing<'_>,
    ) -> Result<String, StoreError> {
        let sealed = Content::Sealed(client.sealer.protect(payload));
        client
            .store
            .put(user, &sealed, expires_at(payload), replacing)
            .await
    }

    /// Replaces the connection with the time it ended. That note keeps out what an old device still holds, and goes
    /// when everything made before it has expired.
    async fn end(
        &self,
        client: &Client,
        user: &str,
        replacing: Replacing<'_>,
    ) -> Result<(), StoreError> {
        let now = self.clock.now().timestamp();
        let expires = now + LIFETIME_DAYS * 86_400;
        client
            .store
            .put(user, &Content::Ended(now), expires, replacing)
            .await
            .map(|_| ())
    }

    /// Ends the connection for every browser and device of `user`.
    pub async fn disconnect(&self, user: &str) -> Result<(), SpotifyError> {
        let client = self.client()?;
        let connection = self.connection(user, None).await?;
        self.end(client, user, Replacing::Anything).await?;
        if let Some(c) = connection {
            self.forget(&c.payload.refresh_token);
        }
        Ok(())
    }

    /// Trades a sign-in's code for a connection and keeps it for `user`, in place of any other.
    async fn connect(&self, user: &str, code: &str) -> Result<(), SpotifyError> {
        let refresh_token = self.exchange(code).await?;
        let mut payload = Payload::new(refresh_token, self.clock.now().timestamp());
        payload.user = Some(user.to_owned());
        self.save(self.client()?, user, &payload, Replacing::Anything)
            .await?;
        Ok(())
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
        for key in [held, &token.refresh] {
            tokens.insert(hash(key), token.clone());
        }
    }

    /// Drops what is held in memory for a connection.
    fn forget(&self, refresh_token: &str) {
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

    fn held(&self, refresh_token: &str) -> Option<Token> {
        self.lock().get(&hash(refresh_token)).cloned()
    }

    /// The token is good for a request: not about to expire, and not the one Spotify just refused.
    fn usable(&self, token: &Token, rejected: Option<&str>) -> bool {
        token.expires_at - self.clock.now() > REFRESH_LEAD
            && rejected != Some(token.access.as_str())
    }

    /// A usable access token. `rejected`: the one Spotify just refused.
    async fn token(
        self: &Arc<Self>,
        user: &str,
        connection: &Connection,
        rejected: Option<&str>,
    ) -> Result<Token, SpotifyError> {
        let stored = &connection.payload.refresh_token;
        if let Some(t) = self.held(stored)
            && t.refresh == *stored
            && self.usable(&t, rejected)
        {
            return Ok(t);
        }
        // A task of its own: a page that goes away mid-refresh must not lose a replaced refresh token.
        let this = Arc::clone(self);
        let (user, rejected) = (user.to_owned(), rejected.map(str::to_owned));
        tokio::spawn(async move { this.refresh(&user, rejected.as_deref()).await })
            .await
            .unwrap_or(Err(SpotifyError::Upstream))
    }

    /// Refreshes the stored connection, and stores a refresh token Spotify replaced. Another instance may do the
    /// same meanwhile (two revisions run during a deploy), so a lost write or a refused token reads the store again.
    async fn refresh(&self, user: &str, rejected: Option<&str>) -> Result<Token, SpotifyError> {
        let client = self.client()?;
        let _one = self.refreshing.lock().await;
        for _ in 0..ATTEMPTS {
            let Some(mut connection) = self.connection(user, None).await? else {
                return Err(SpotifyError::NotConnected);
            };
            let stored = connection.payload.refresh_token.clone();
            let replacing = Replacing::Version(&connection.version);
            let held = self.held(&stored);
            let token = match held.as_ref().filter(|t| self.usable(t, rejected)) {
                Some(t) => t.clone(),
                None => {
                    let current = held.map_or_else(|| stored.clone(), |t| t.refresh);
                    let form = [("grant_type", "refresh_token"), ("refresh_token", &current)];
                    match self.post_token(&form).await {
                        Ok((access, expires_at, replaced)) => Token {
                            access,
                            expires_at,
                            refresh: replaced.unwrap_or(current),
                        },
                        Err(SpotifyError::Reconnect) => {
                            self.forget(&stored);
                            match self.end(client, user, replacing).await {
                                Err(StoreError::Conflict) => continue,
                                _ => return Err(SpotifyError::Reconnect),
                            }
                        }
                        Err(e) => return Err(e),
                    }
                }
            };
            self.remember(&stored, &token);
            if token.refresh == stored {
                return Ok(token);
            }
            connection.payload.refresh_token.clone_from(&token.refresh);
            match self
                .save(client, user, &connection.payload, replacing)
                .await
            {
                Err(StoreError::Conflict) => {}
                // Not stored: it stays in memory, and the next request tries again.
                Ok(_) | Err(StoreError::Unavailable) => return Ok(token),
            }
        }
        Err(SpotifyError::Store)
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

    /// GETs a Web API path for a connected person.
    async fn get(
        self: &Arc<Self>,
        user: &str,
        connection: &Connection,
        path: &str,
    ) -> Result<Value, SpotifyError> {
        let mut token = self.token(user, connection, None).await?;
        let mut retried = false;
        loop {
            let request = OutRequest::get(format!("{}{path}", self.api_base))
                .header(header::AUTHORIZATION, &format!("Bearer {}", token.access));
            let (status, headers, body) = self.send(request).await?;
            if status == StatusCode::UNAUTHORIZED && !retried {
                retried = true;
                token = self.token(user, connection, Some(&token.access)).await?;
                continue;
            }
            if status.is_success() {
                return Ok(body);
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
