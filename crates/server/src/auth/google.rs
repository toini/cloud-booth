//! The server's half of Google's authorization-code flow (`GoogleOAuth.cs`, ADR 20261101-38): code
//! exchange, refresh and revocation, with the client secret. Nothing here logs a token, a code or a
//! response body. `is_available` is the feature flag behind `/api/auth/config`.

use serde_json::Value;

use super::cookie::Sealer;
use super::identity::{self, DEFAULT_GOOGLE_CLIENT_ID};
use crate::StartupError;
use crate::config::{Config, utf16_len};
use crate::transport::{OutRequest, SharedTransport};

pub const DEFAULT_TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
pub const DEFAULT_REVOKE_ENDPOINT: &str = "https://oauth2.googleapis.com/revoke";
/// What GIS's popup mode uses in place of a real redirect URI.
pub const POPUP_REDIRECT_URI: &str = "postmessage";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantStatus {
    Ok,
    InvalidGrant,
    Failed,
}

/// One answer from the token endpoint. `refresh_token` only on a code exchange.
#[derive(Debug, Clone)]
pub struct Grant {
    pub status: GrantStatus,
    pub access_token: Option<String>,
    pub expires_in: i64,
    pub refresh_token: Option<String>,
    pub error: Option<String>,
}

impl Grant {
    #[must_use]
    pub fn failed(error: &str) -> Self {
        Self {
            status: GrantStatus::Failed,
            access_token: None,
            expires_in: 0,
            refresh_token: None,
            error: Some(error.into()),
        }
    }
}

/// The secret sessions are sealed with and the ones it replaced; `None` when unset or too short.
pub(crate) fn cookie_secrets(config: &Config) -> Option<(String, Vec<String>)> {
    let current = config
        .get("AuthSession:CookieSecret")
        .map(str::trim)
        .filter(|s| utf16_len(s) >= 32)?;
    let previous = identity::split(
        config
            .get("AuthSession:PreviousCookieSecrets")
            .unwrap_or(""),
        &[',', ';', ' ', '\n'],
    )
    .filter(|s| utf16_len(s) >= 32)
    .map(str::to_owned)
    .collect();
    Some((current.to_owned(), previous))
}

pub struct GoogleOAuth {
    transport: SharedTransport,
    client_secret: Option<String>,
    pub client_id: String,
    pub token_endpoint: String,
    pub revoke_endpoint: String,
    pub cookie: Option<Sealer>,
    pub device: Option<Sealer>,
}

impl GoogleOAuth {
    pub fn new(config: &Config, transport: SharedTransport) -> Result<Self, StartupError> {
        let client_id = config
            .get_nonempty("GoogleOAuth:ClientId")
            .or_else(|| config.get_nonempty("RemoteAuth:GoogleClientId"))
            .unwrap_or(DEFAULT_GOOGLE_CLIENT_ID)
            .to_owned();
        let client_secret = config
            .get_nonempty("GoogleOAuth:ClientSecret")
            .map(|s| s.trim().to_owned());

        let (cookie, device) = match cookie_secrets(config) {
            Some((current, previous)) => (
                Sealer::cookie(&current, &previous).ok(),
                Sealer::device(&current, &previous).ok(),
            ),
            None => {
                if config
                    .get("AuthSession:CookieSecret")
                    .is_some_and(|s| !s.trim().is_empty())
                {
                    tracing::warn!(
                        "AuthSession:CookieSecret is shorter than 32 characters; the code flow stays off"
                    );
                }
                (None, None)
            }
        };

        if client_secret.is_some() && cookie.is_none() {
            tracing::warn!(
                "GoogleOAuth:ClientSecret is set but AuthSession:CookieSecret is not; the code flow stays off"
            );
        } else if client_secret.is_none() {
            tracing::info!(
                "GoogleOAuth:ClientSecret is not set; the page uses the token model (no refresh token)"
            );
        }

        // A test seam, like RemoteAuth:FakeUsers. Outside Development a changed endpoint would send the
        // client secret and every refresh token somewhere else, so the server refuses to start.
        let token_endpoint = config.get_nonempty("GoogleOAuth:TokenEndpoint");
        let revoke_endpoint = config.get_nonempty("GoogleOAuth:RevokeEndpoint");
        if (token_endpoint.is_some() || revoke_endpoint.is_some()) && !config.is_development() {
            return Err(StartupError(
                "GoogleOAuth:TokenEndpoint/RevokeEndpoint are a test seam and must not be set outside Development".into(),
            ));
        }

        Ok(Self {
            transport,
            client_secret,
            client_id,
            token_endpoint: token_endpoint.unwrap_or(DEFAULT_TOKEN_ENDPOINT).to_owned(),
            revoke_endpoint: revoke_endpoint
                .unwrap_or(DEFAULT_REVOKE_ENDPOINT)
                .to_owned(),
            cookie,
            device,
        })
    }

    /// The browser code flow: both the client secret and a cookie secret are configured.
    #[must_use]
    pub fn is_available(&self) -> bool {
        self.client_secret.is_some() && self.cookie.is_some()
    }

    /// Trades a GIS popup code for access and refresh tokens.
    pub async fn exchange_code(&self, code: &str) -> Grant {
        let Some(secret) = &self.client_secret else {
            return Grant::failed("not_configured");
        };
        self.post_token(
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", POPUP_REDIRECT_URI),
                ("client_id", &self.client_id),
                ("client_secret", secret),
            ],
            "authorization_code",
        )
        .await
    }

    /// A native PKCE code (ADR 20261220-52 §2). An Android client has no secret; the web client's is
    /// sent only when the code was issued to the web client.
    pub async fn exchange_device_code(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
        client_id: &str,
    ) -> Grant {
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("code_verifier", verifier),
            ("redirect_uri", redirect_uri),
            ("client_id", client_id),
        ];
        if let Some(secret) = self.secret_for(client_id) {
            form.push(("client_secret", secret));
        }
        self.post_token(&form, "authorization_code").await
    }

    /// A server auth code from Android's Authorization API (`requestOfflineAccess(webClientId)`), issued
    /// to the web client (ADR 20261220-52, amendment 2026-12-20). It is redeemed with the web client's
    /// secret, an empty `redirect_uri` and no verifier, as Google's Android offline-access sample does.
    pub async fn exchange_server_auth_code(&self, code: &str) -> Grant {
        let Some(secret) = &self.client_secret else {
            return Grant::failed("not_configured");
        };
        self.post_token(
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", ""),
                ("client_id", &self.client_id),
                ("client_secret", secret),
            ],
            "authorization_code",
        )
        .await
    }

    /// Whether a refresh token of this client belongs to the web client, whose grant the browser
    /// session shares. A session without a `cid` predates device sessions and is the web client's.
    #[must_use]
    pub fn is_web_client(&self, client_id: Option<&str>) -> bool {
        client_id.is_none_or(|id| id == self.client_id)
    }

    /// A fresh access token for a refresh token, refreshed with the client it was issued to.
    pub async fn refresh(&self, refresh_token: &str, client_id: Option<&str>) -> Grant {
        let client_id = client_id.unwrap_or(&self.client_id);
        let secret = self.secret_for(client_id);
        if client_id == self.client_id && secret.is_none() {
            return Grant::failed("not_configured");
        }
        let mut form = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", client_id),
        ];
        if let Some(secret) = secret {
            form.push(("client_secret", secret));
        }
        self.post_token(&form, "refresh_token").await
    }

    fn secret_for(&self, client_id: &str) -> Option<&str> {
        (client_id == self.client_id)
            .then_some(self.client_secret.as_deref())
            .flatten()
    }

    /// Revokes at Google. Revoking either token of a grant ends the whole grant.
    pub async fn revoke(&self, token: &str) -> bool {
        match self
            .transport
            .send(OutRequest::form(&self.revoke_endpoint, [("token", token)]))
            .await
        {
            Ok(r) if r.status.is_success() => true,
            Ok(r) => {
                tracing::warn!(status = r.status.as_u16(), "Google revoke answered");
                false
            }
            Err(e) => {
                tracing::warn!(error = %e, "Google revoke failed");
                false
            }
        }
    }

    async fn post_token(&self, form: &[(&str, &str)], grant_type: &str) -> Grant {
        let response = match self
            .transport
            .send(OutRequest::form(&self.token_endpoint, form.iter().copied()))
            .await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %e, "Google token endpoint unreachable");
                return Grant::failed("unreachable");
            }
        };
        let status = response.status;
        let Ok(text) = response.text().await else {
            return Grant::failed("unreachable");
        };
        let Ok(root) = serde_json::from_str::<Value>(&text) else {
            tracing::warn!(
                status = status.as_u16(),
                "Google token endpoint answered without JSON"
            );
            return Grant::failed("bad_response");
        };

        if !status.is_success() {
            // Only Google's error code: the description can echo request details.
            let error = str_of(&root, "error").unwrap_or("unknown").to_owned();
            tracing::info!(status = status.as_u16(), error = %error, grant_type, "Google token endpoint refused");
            let kind = if error == "invalid_grant" {
                GrantStatus::InvalidGrant
            } else {
                GrantStatus::Failed
            };
            return Grant {
                status: kind,
                access_token: None,
                expires_in: 0,
                refresh_token: None,
                error: Some(error),
            };
        }

        let Some(access) = str_of(&root, "access_token").filter(|a| !a.is_empty()) else {
            return Grant::failed("no_access_token");
        };
        let expires_in = root
            .get("expires_in")
            .and_then(Value::as_i64)
            .filter(|s| *s > 0)
            .unwrap_or(3600);
        Grant {
            status: GrantStatus::Ok,
            access_token: Some(access.to_owned()),
            expires_in,
            refresh_token: str_of(&root, "refresh_token").map(str::to_owned),
            error: None,
        }
    }
}

fn str_of<'a>(e: &'a Value, name: &str) -> Option<&'a str> {
    e.get(name)?.as_str()
}
