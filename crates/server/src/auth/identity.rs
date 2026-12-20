//! Who is calling (`RemoteAuth.cs`, ADR 20261018-63 §3): a Google access token is checked with
//! tokeninfo (issued to one of our OAuth clients, carrying `drive.readonly`, not expired), Drive's
//! `about` gives a stable user id, and the allowlist decides. Also the remote tickets.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};

use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::config::{Config, utf16_len};
use crate::crypto::{fixed_time_eq, hmac_sha256};
use crate::transport::{OutRequest, SharedTransport};
use crate::{StartupError, b64};

pub const DRIVE_READONLY_SCOPE: &str = "https://www.googleapis.com/auth/drive.readonly";
/// The OAuth client in auth.js. Public, not a secret.
pub const DEFAULT_GOOGLE_CLIENT_ID: &str =
    "219145501841-n6pki0jbvkue0u3vusmnguld6m4fugp9.apps.googleusercontent.com";
pub const TOKENINFO_URL: &str = "https://oauth2.googleapis.com/tokeninfo";
pub const DRIVE_ABOUT_URL: &str =
    "https://www.googleapis.com/drive/v3/about?fields=user(permissionId,emailAddress)";
const TICKET_LIFETIME_SECS: i64 = 60;
const MAX_CACHED: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserIdentity {
    pub user_key: String,
    pub label: String,
}

pub struct RemoteAuth {
    transport: SharedTransport,
    secret: Vec<u8>,
    client_ids: Vec<String>,
    allowed: HashSet<String>,
    require_allowlist: bool,
    fake_users: HashMap<String, String>,
    cache: Mutex<HashMap<String, (UserIdentity, DateTime<Utc>)>>,
}

impl RemoteAuth {
    pub fn new(config: &Config, transport: SharedTransport) -> Result<Self, StartupError> {
        // The allowed `aud`/`azp`: RemoteAuth:GoogleClientIds (ADR 20261220-52), plus the old single
        // RemoteAuth:GoogleClientId, else the web client.
        let mut client_ids: Vec<String> = Vec::new();
        for id in split(
            config.get("RemoteAuth:GoogleClientIds").unwrap_or(""),
            &[',', ';', ' '],
        )
        .chain(
            config
                .get_nonempty("RemoteAuth:GoogleClientId")
                .map(str::trim),
        ) {
            if !id.is_empty() && !client_ids.iter().any(|c| c == id) {
                client_ids.push(id.to_owned());
            }
        }
        if client_ids.is_empty() {
            client_ids.push(DEFAULT_GOOGLE_CLIENT_ID.to_owned());
        }

        let secret = ticket_secret(config).unwrap_or_else(|| {
            // Fine while the service runs one instance: tickets live a minute and rooms live in memory.
            tracing::warn!("RemoteAuth:TicketSecret is not set; using a per-process random secret");
            let mut s = vec![0u8; 32];
            rand::rngs::OsRng.fill_bytes(&mut s);
            s
        });

        // Emails or Drive permission ids. Outside Development an empty list lets nobody in.
        let allowed: HashSet<String> = split(
            config.get("RemoteAuth:AllowedUsers").unwrap_or(""),
            &[',', ';', ' '],
        )
        .map(str::to_lowercase)
        .collect();
        let require_allowlist = !config.is_development();
        if require_allowlist && allowed.is_empty() {
            tracing::warn!(
                "RemoteAuth:AllowedUsers is empty; remote control is refused for every user"
            );
        }

        // "token=user;token2=user2": a test seam for the e2e suite. Never in production.
        let fake_users: HashMap<String, String> =
            split(config.get("RemoteAuth:FakeUsers").unwrap_or(""), &[';'])
                .filter_map(|pair| pair.split_once('='))
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect();
        if !fake_users.is_empty() && !config.is_development() {
            return Err(StartupError(
                "RemoteAuth:FakeUsers is a test seam and must not be set outside Development"
                    .into(),
            ));
        }

        Ok(Self {
            transport,
            secret,
            client_ids,
            allowed,
            require_allowlist,
            fake_users,
            cache: Mutex::new(HashMap::new()),
        })
    }

    /// The OAuth clients whose tokens are accepted.
    #[must_use]
    pub fn client_ids(&self) -> &[String] {
        &self.client_ids
    }

    /// Validates a Google access token. `None` when it is not acceptable.
    pub async fn identify(&self, access_token: &str) -> Option<UserIdentity> {
        if access_token.trim().is_empty() {
            return None;
        }
        if !self.fake_users.is_empty() {
            let fake = self.fake_users.get(access_token)?;
            return self.allow(fake, Some(fake));
        }

        let cache_key = hex::encode_upper(Sha256::digest(access_token.as_bytes()));
        {
            let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((user, expires)) = cache.get(&cache_key)
                && *expires > Utc::now()
            {
                return Some(user.clone());
            }
        }

        let encoded: String = form_urlencoded::byte_serialize(access_token.as_bytes()).collect();
        let info = self
            .transport
            .send(OutRequest::get(format!(
                "{TOKENINFO_URL}?access_token={encoded}"
            )))
            .await
            .ok()?;
        if !info.status.is_success() {
            return None;
        }
        let root: Value = serde_json::from_str(&info.text().await.ok()?).ok()?;

        // Issued to this app, not to some other client the caller controls.
        let aud = loose_str(&root, "aud");
        let azp = loose_str(&root, "azp");
        if !self
            .client_ids
            .iter()
            .any(|id| aud.as_deref() == Some(id.as_str()) || azp.as_deref() == Some(id.as_str()))
        {
            return None;
        }
        let scope = loose_str(&root, "scope").unwrap_or_default();
        if !scope.split(' ').any(|s| s == DRIVE_READONLY_SCOPE) {
            return None;
        }
        let expires_in: i64 = loose_str(&root, "expires_in")?.parse().ok()?;
        if expires_in <= 0 {
            return None;
        }

        let about = self
            .transport
            .send(OutRequest::get(DRIVE_ABOUT_URL).header(
                http::header::AUTHORIZATION,
                &format!("Bearer {access_token}"),
            ))
            .await
            .ok()?;
        if !about.status.is_success() {
            return None;
        }
        let about: Value = serde_json::from_str(&about.text().await.ok()?).ok()?;
        let user = about.get("user")?;
        let permission_id = loose_str(user, "permissionId").filter(|p| !p.is_empty())?;
        let email = loose_str(user, "emailAddress");

        let identity = self.allow(&permission_id, email.as_deref())?;
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.len() >= MAX_CACHED {
            let now = Utc::now();
            cache.retain(|_, (_, expires)| *expires > now);
            if cache.len() >= MAX_CACHED {
                cache.clear();
            }
        }
        cache.insert(
            cache_key,
            (identity.clone(), Utc::now() + Duration::seconds(expires_in)),
        );
        Some(identity)
    }

    fn allow(&self, user_id: &str, email: Option<&str>) -> Option<UserIdentity> {
        let user_key = self.user_key(user_id);
        if (!self.allowed.is_empty() || self.require_allowlist)
            && !self.allowed.contains(&user_id.to_lowercase())
            && !email.is_some_and(|e| self.allowed.contains(&e.to_lowercase()))
        {
            // The key prefix is enough to recognise a user in the logs; the Google id and email are not logged.
            tracing::warn!(
                user = &user_key[..8],
                "Remote control refused: not in RemoteAuth:AllowedUsers"
            );
            return None;
        }
        Some(UserIdentity {
            label: user_key[..8].to_owned(),
            user_key,
        })
    }

    fn user_key(&self, user_id: &str) -> String {
        let mut hex = hex::encode(self.hmac(format!("user:{user_id}").as_bytes()));
        hex.truncate(32);
        hex
    }

    fn hmac(&self, data: &[u8]) -> [u8; 32] {
        hmac_sha256(&self.secret, data)
    }

    /// A 60 s ticket: `base64url("{userKey}|{exp}").base64url(hmac)`.
    #[must_use]
    pub fn issue_ticket(&self, user: &UserIdentity) -> String {
        let expires = Utc::now().timestamp() + TICKET_LIFETIME_SECS;
        let payload = format!("{}|{expires}", user.user_key);
        format!(
            "{}.{}",
            b64::encode(payload.as_bytes()),
            b64::encode(&self.hmac(payload.as_bytes()))
        )
    }

    /// The ticket's user key, or `None` if forged or expired.
    #[must_use]
    pub fn validate_ticket(&self, ticket: Option<&str>) -> Option<String> {
        let ticket = ticket.filter(|t| !t.is_empty())?;
        let parts: Vec<&str> = ticket.split('.').collect();
        if parts.len() != 2 {
            return None;
        }
        let payload = b64::decode(parts[0])?;
        let mac = b64::decode(parts[1])?;
        if !fixed_time_eq(&mac, &self.hmac(&payload)) {
            return None;
        }
        let text = String::from_utf8_lossy(&payload);
        let fields: Vec<&str> = text.split('|').collect();
        if fields.len() != 2 {
            return None;
        }
        let expires: i64 = fields[1].parse().ok()?;
        if Utc::now().timestamp() > expires {
            return None;
        }
        Some(fields[0].to_owned())
    }
}

/// `RemoteAuth:TicketSecret` when it is at least 32 characters (shared with the Cast tickets).
pub fn ticket_secret(config: &Config) -> Option<Vec<u8>> {
    config
        .get("RemoteAuth:TicketSecret")
        .filter(|s| utf16_len(s) >= 32)
        .map(|s| s.as_bytes().to_vec())
}

/// C#'s `Split(separators, RemoveEmptyEntries | TrimEntries)`.
pub fn split<'a>(value: &'a str, separators: &'a [char]) -> impl Iterator<Item = &'a str> + 'a {
    value
        .split(separators)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// RemoteAuth's `Str`: a string as-is, any other value as its JSON text.
fn loose_str(e: &Value, name: &str) -> Option<String> {
    match e.get(name)? {
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::transport::{BoxFuture, OutResponse, Transport, TransportError};

    struct Nothing;
    impl Transport for Nothing {
        fn send(&self, _: OutRequest) -> BoxFuture<'_, Result<OutResponse, TransportError>> {
            Box::pin(async { Err(TransportError::Failed("no network in tests".into())) })
        }
    }

    const TICKET_SECRET: &str = "a-ticket-secret-that-is-at-least-32-characters!";

    fn auth(pairs: &[(&str, &str)]) -> RemoteAuth {
        let mut config = Config::from_pairs(pairs.iter().copied());
        config.set("RemoteAuth:TicketSecret", TICKET_SECRET);
        RemoteAuth::new(&config, Arc::new(Nothing)).unwrap()
    }

    #[test]
    fn user_key_and_ticket_match_the_csharp_algorithm() {
        let a = auth(&[("ASPNETCORE_ENVIRONMENT", "Development")]);
        // Computed by the C# algorithm (HMACSHA256 over "user:toni", lowercase hex, 32 chars).
        assert_eq!(a.user_key("toni"), "fb29ea9a512e422f50f5c4caffa1abe2");
        // A ticket the C# server issued, expiring in 2100.
        let ticket = "ZmIyOWVhOWE1MTJlNDIyZjUwZjVjNGNhZmZhMWFiZTJ8NDEwMjQ0NDgwMA.1xWAw5Jj-DXMAN6HDciGuOCEiyN6CRPdT_gkPNg6MIU";
        assert_eq!(
            a.validate_ticket(Some(ticket)).as_deref(),
            Some("fb29ea9a512e422f50f5c4caffa1abe2")
        );
    }

    #[test]
    fn tickets_round_trip_and_forgeries_fail() {
        let a = auth(&[("ASPNETCORE_ENVIRONMENT", "Development")]);
        let user = UserIdentity {
            user_key: "k".repeat(32),
            label: "k".repeat(8),
        };
        let ticket = a.issue_ticket(&user);
        assert_eq!(a.validate_ticket(Some(&ticket)), Some(user.user_key));
        let tampered = format!("{}x", ticket);
        assert_eq!(a.validate_ticket(Some(&tampered)), None);
        assert_eq!(a.validate_ticket(Some("a.b.c")), None);
        assert_eq!(a.validate_ticket(None), None);
    }

    #[tokio::test]
    async fn fake_users_and_the_allowlist() {
        let a = auth(&[
            ("ASPNETCORE_ENVIRONMENT", "Development"),
            (
                "RemoteAuth:FakeUsers",
                "fixture-access-token=toni;other-user-token=mallory",
            ),
            ("RemoteAuth:AllowedUsers", "Toni"),
        ]);
        assert!(a.identify("fixture-access-token").await.is_some());
        assert!(a.identify("other-user-token").await.is_none());
        assert!(a.identify("unknown").await.is_none());
    }

    #[tokio::test]
    async fn development_with_no_allowlist_lets_everyone_in() {
        let a = auth(&[
            ("ASPNETCORE_ENVIRONMENT", "Development"),
            ("RemoteAuth:FakeUsers", "t=anyone"),
        ]);
        assert!(a.identify("t").await.is_some());
    }

    #[test]
    fn fake_users_outside_development_refuse_to_start() {
        let config = Config::from_pairs([("RemoteAuth:FakeUsers", "a=b")]);
        assert!(RemoteAuth::new(&config, Arc::new(Nothing)).is_err());
    }

    #[test]
    fn client_ids_take_the_list_and_the_old_single_key() {
        let a = auth(&[
            ("RemoteAuth:GoogleClientIds", "web.apps, android.apps"),
            ("RemoteAuth:GoogleClientId", "legacy.apps"),
        ]);
        assert_eq!(a.client_ids(), ["web.apps", "android.apps", "legacy.apps"]);
        assert_eq!(auth(&[]).client_ids(), [DEFAULT_GOOGLE_CLIENT_ID]);
    }
}
