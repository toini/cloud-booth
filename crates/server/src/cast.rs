//! Media tickets for a Cast device or Media3 (`CastTickets.cs`, `CastEndpoints.cs`, ADR 20261025-71).
//! The URL carries `base64url("c1|grant|file|exp").base64url(hmac)` under an HKDF key of
//! `RemoteAuth:TicketSecret` (info `traktor-google-drive/cast-ticket/v1`); the Google token stays in
//! memory behind `grant`, and the sender pushes each renewed token there with a renew key.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::Response;
use bytes::Bytes;
use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use regex::Regex;
use serde_json::json;

use crate::auth::identity::ticket_secret;
use crate::config::Config;
use crate::crypto::{fixed_time_eq, hkdf_sha256_32, hmac_sha256};
use crate::web::{self, is_same_origin, request_host};
use crate::{AppState, b64, re};

/// Hard cap on one URL.
pub const TICKET_LIFETIME: Duration = Duration::hours(4);
/// A Google access token lives an hour; never hold one longer.
pub const MAX_TOKEN_LIFETIME: Duration = Duration::hours(1);
const MAX_GRANTS: usize = 256;
const VERSION: &str = "c1";
// The project's old name stays: a new string derives a new key and refuses the tickets in use (ADR 20261224-58).
const KEY_INFO: &[u8] = b"traktor-google-drive/cast-ticket/v1";

static FILE_ID: LazyLock<Regex> = LazyLock::new(|| re("^[A-Za-z0-9_-]{1,200}$"));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Ok,
    Invalid,
    Expired,
    WrongFile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    pub verdict: Verdict,
    pub grant_id: String,
    pub file_id: String,
    exp: i64,
}

impl Checked {
    fn invalid() -> Self {
        Self {
            verdict: Verdict::Invalid,
            grant_id: String::new(),
            file_id: String::new(),
            exp: 0,
        }
    }
}

#[derive(Debug, Clone)]
struct Grant {
    token: String,
    token_expires: DateTime<Utc>,
    ticket_expires: DateTime<Utc>,
}

pub struct Issued {
    pub ticket: String,
    pub renew_key: String,
    pub expires_at: DateTime<Utc>,
}

pub struct CastTickets {
    key: [u8; 32],
    grants: Mutex<HashMap<String, Grant>>,
}

impl CastTickets {
    #[must_use]
    pub fn new(config: &Config) -> Self {
        // The same secret as the remote tickets, never the same key.
        let secret = ticket_secret(config).unwrap_or_else(|| {
            tracing::warn!(
                "RemoteAuth:TicketSecret is not set; Cast tickets use a per-process random key"
            );
            let mut s = vec![0u8; 32];
            rand::rngs::OsRng.fill_bytes(&mut s);
            s
        });
        Self {
            key: hkdf_sha256_32(&secret, KEY_INFO),
            grants: Mutex::new(HashMap::new()),
        }
    }

    #[must_use]
    pub fn is_valid_file_id(file_id: &str) -> bool {
        FILE_ID.is_match(file_id)
    }

    /// One ticket per LOAD, scoped to that file. `None` for a file id that is not a Drive id.
    pub fn issue(
        &self,
        file_id: &str,
        token: &str,
        token_expires: Option<DateTime<Utc>>,
    ) -> Option<Issued> {
        if !Self::is_valid_file_id(file_id) {
            return None;
        }
        let mut grant = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut grant);
        let grant_id = b64::encode(&grant);
        let exp = (Utc::now() + TICKET_LIFETIME).timestamp();
        let expires = DateTime::from_timestamp(exp, 0).unwrap_or_default();
        let payload = format!("{VERSION}|{grant_id}|{file_id}|{exp}");
        let ticket = format!(
            "{}.{}",
            b64::encode(payload.as_bytes()),
            b64::encode(&hmac_sha256(&self.key, payload.as_bytes()))
        );
        self.store(&grant_id, token, token_expires, expires);
        Some(Issued {
            ticket,
            renew_key: self.renew_key_for(&grant_id),
            expires_at: expires,
        })
    }

    /// Checks the signature, the expiry and, when `file_id` is given, that the ticket names that file.
    #[must_use]
    pub fn validate(&self, ticket: Option<&str>, file_id: Option<&str>) -> Checked {
        let Some(ticket) = ticket.filter(|t| !t.is_empty()) else {
            return Checked::invalid();
        };
        let parts: Vec<&str> = ticket.split('.').collect();
        if parts.len() != 2 {
            return Checked::invalid();
        }
        let (Some(payload), Some(mac)) = (b64::decode(parts[0]), b64::decode(parts[1])) else {
            return Checked::invalid();
        };
        if !fixed_time_eq(&mac, &hmac_sha256(&self.key, &payload)) {
            return Checked::invalid();
        }
        let text = String::from_utf8_lossy(&payload);
        let fields: Vec<&str> = text.split('|').collect();
        let exp = match fields.get(3).map(|f| f.parse::<i64>()) {
            Some(Ok(exp)) if fields.len() == 4 && fields[0] == VERSION => exp,
            _ => return Checked::invalid(),
        };
        let checked = |verdict| Checked {
            verdict,
            grant_id: fields[1].to_owned(),
            file_id: fields[2].to_owned(),
            exp,
        };
        if Utc::now().timestamp() > exp {
            return checked(Verdict::Expired);
        }
        if file_id.is_some_and(|f| f != fields[2]) {
            return checked(Verdict::WrongFile);
        }
        checked(Verdict::Ok)
    }

    /// Puts a renewed token behind an existing ticket (also how a grant comes back after a restart).
    pub fn renew(
        &self,
        ticket: Option<&str>,
        renew_key: Option<&str>,
        token: &str,
        token_expires: Option<DateTime<Utc>>,
    ) -> Verdict {
        let check = self.validate(ticket, None);
        if check.verdict != Verdict::Ok {
            return check.verdict;
        }
        if !self.renew_key_matches(&check.grant_id, renew_key) {
            return Verdict::Invalid;
        }
        let ticket_expires = DateTime::from_timestamp(check.exp, 0).unwrap_or_default();
        self.store(&check.grant_id, token, token_expires, ticket_expires);
        Verdict::Ok
    }

    /// Forgets the token behind a ticket.
    pub fn revoke(&self, ticket: Option<&str>, renew_key: Option<&str>) -> Verdict {
        let check = self.validate(ticket, None);
        if check.verdict == Verdict::Invalid || !self.renew_key_matches(&check.grant_id, renew_key)
        {
            return Verdict::Invalid;
        }
        self.lock().remove(&check.grant_id);
        Verdict::Ok
    }

    /// The Google token behind a validated grant, or `None` when none is held (any more).
    pub fn token_for(&self, grant_id: &str) -> Option<String> {
        let mut grants = self.lock();
        let grant = grants.get(grant_id)?;
        let now = Utc::now();
        if grant.token_expires <= now || grant.ticket_expires <= now {
            grants.remove(grant_id);
            return None;
        }
        Some(grant.token.clone())
    }

    fn store(
        &self,
        grant_id: &str,
        token: &str,
        token_expires: Option<DateTime<Utc>>,
        ticket_expires: DateTime<Utc>,
    ) {
        let now = Utc::now();
        let cap = now + MAX_TOKEN_LIFETIME;
        let mut until = token_expires.filter(|t| *t < cap).unwrap_or(cap);
        if until > ticket_expires {
            until = ticket_expires;
        }
        let mut grants = self.lock();
        grants.insert(
            grant_id.to_owned(),
            Grant {
                token: token.to_owned(),
                token_expires: until,
                ticket_expires,
            },
        );
        grants.retain(|_, g| g.token_expires > now);
        let excess = grants.len().saturating_sub(MAX_GRANTS);
        if excess > 0 {
            let mut by_expiry: Vec<(String, DateTime<Utc>)> = grants
                .iter()
                .map(|(k, g)| (k.clone(), g.token_expires))
                .collect();
            by_expiry.sort_by_key(|(_, e)| *e);
            for (k, _) in by_expiry.into_iter().take(excess) {
                grants.remove(&k);
            }
        }
    }

    fn renew_key_for(&self, grant_id: &str) -> String {
        b64::encode(&hmac_sha256(
            &self.key,
            format!("renew|{grant_id}").as_bytes(),
        ))
    }

    fn renew_key_matches(&self, grant_id: &str, renew_key: Option<&str>) -> bool {
        let Some(renew_key) = renew_key.filter(|k| !k.is_empty()) else {
            return false;
        };
        fixed_time_eq(
            self.renew_key_for(grant_id).as_bytes(),
            renew_key.as_bytes(),
        )
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Grant>> {
        self.grants.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    web::authorization(headers, "Bearer", false).filter(|t| !t.is_empty())
}

fn from_unix_ms(ms: Option<i64>) -> Option<DateTime<Utc>> {
    ms.filter(|m| *m > 0)
        .and_then(DateTime::from_timestamp_millis)
}

type Bound = (Option<String>, Option<String>, Option<i64>);

/// The renew/revoke body `{ticket, renewKey, tokenExpiresAt}`.
fn renew_body(headers: &HeaderMap, body: &[u8]) -> Result<Bound, Response> {
    let value = web::read_json_body(headers, body, true).map_err(web::empty)?;
    let v = value.as_ref();
    let ticket = web::str_field(v, "ticket")
        .map_err(web::empty)?
        .map(str::to_owned);
    let renew_key = web::str_field(v, "renewKey")
        .map_err(web::empty)?
        .map(str::to_owned);
    let expires = web::i64_field(v, "tokenExpiresAt").map_err(web::empty)?;
    Ok((ticket, renew_key, expires))
}

/// `POST /api/cast/tickets`: mint. Strict same-origin for a browser; with no `Origin` at all, the
/// Bearer must pass `identify` (a native client).
pub async fn mint(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    let value = match web::read_json_body(&headers, &body, true) {
        Ok(v) => v,
        Err(s) => return web::empty(s),
    };
    let (file_id, expires) = match (
        web::str_field(value.as_ref(), "fileId"),
        web::i64_field(value.as_ref(), "tokenExpiresAt"),
    ) {
        (Ok(f), Ok(e)) => (f, e),
        _ => return web::empty(StatusCode::BAD_REQUEST),
    };
    let native = !headers.contains_key(header::ORIGIN);
    if !native && !is_same_origin(&headers, &request_host(&headers, &uri)) {
        return web::empty(StatusCode::FORBIDDEN);
    }
    let Some(token) = bearer(&headers) else {
        return web::empty(StatusCode::UNAUTHORIZED);
    };
    // A browser always sends `Origin` on a POST, so a request without one is a native client
    // (Media3, ADR 20261220-52). Without the origin check its token has to prove itself instead:
    // issued to one of our OAuth clients and allowlisted, or the relay would serve any Google token.
    if native && state.identity.identify(token).await.is_none() {
        return web::empty(StatusCode::FORBIDDEN);
    }
    let Some(issued) = file_id.and_then(|f| state.cast.issue(f, token, from_unix_ms(expires)))
    else {
        return web::empty(StatusCode::BAD_REQUEST);
    };
    web::json(
        StatusCode::OK,
        &json!({
            "ticket": issued.ticket,
            "renewKey": issued.renew_key,
            "expiresAt": issued.expires_at.timestamp_millis(),
        }),
    )
}

/// `POST /api/cast/tickets/renew`.
pub async fn renew(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    let (ticket, renew_key, expires) = match renew_body(&headers, &body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    if !is_same_origin(&headers, &request_host(&headers, &uri)) {
        return web::empty(StatusCode::FORBIDDEN);
    }
    let Some(token) = bearer(&headers) else {
        return web::empty(StatusCode::UNAUTHORIZED);
    };
    match state.cast.renew(
        ticket.as_deref(),
        renew_key.as_deref(),
        token,
        from_unix_ms(expires),
    ) {
        Verdict::Ok => web::empty(StatusCode::NO_CONTENT),
        // Past its hard cap: the sender has to mint a new one and reload.
        Verdict::Expired => web::empty(StatusCode::GONE),
        _ => web::empty(StatusCode::FORBIDDEN),
    }
}

/// `POST /api/cast/tickets/revoke`.
pub async fn revoke(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    let (ticket, renew_key, _) = match renew_body(&headers, &body) {
        Ok(b) => b,
        Err(r) => return r,
    };
    if !is_same_origin(&headers, &request_host(&headers, &uri)) {
        return web::empty(StatusCode::FORBIDDEN);
    }
    match state.cast.revoke(ticket.as_deref(), renew_key.as_deref()) {
        Verdict::Ok => web::empty(StatusCode::NO_CONTENT),
        _ => web::empty(StatusCode::FORBIDDEN),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tickets() -> CastTickets {
        CastTickets::new(&Config::from_pairs([(
            "RemoteAuth:TicketSecret",
            "a-ticket-secret-that-is-at-least-32-characters!",
        )]))
    }

    // Computed by the C# algorithm (HKDF-derived key, HMACSHA256), expiring in 2100.
    const CSHARP_TICKET: &str = "YzF8Z3JhbnQtMDEyMzQ1Njc4OWFiY2RlZnxmaWxlLTF8NDEwMjQ0NDgwMA.qEnxJ55mBhq-W13yc2Si1G_rhkq0lduYfDjgnRudI_0";
    const CSHARP_RENEW_KEY: &str = "GvRmPI8qhaEwCF-ptneOK3dEMnNxQ3dlmt9fnrS_qy0";

    #[test]
    fn accepts_a_ticket_and_renew_key_from_the_csharp_server() {
        let t = tickets();
        let check = t.validate(Some(CSHARP_TICKET), Some("file-1"));
        assert_eq!(check.verdict, Verdict::Ok);
        assert_eq!(check.grant_id, "grant-0123456789abcdef");
        assert_eq!(t.renew_key_for("grant-0123456789abcdef"), CSHARP_RENEW_KEY);
        assert_eq!(
            t.validate(Some(CSHARP_TICKET), Some("file-2")).verdict,
            Verdict::WrongFile
        );
        // A restart lost the token, the renewal puts it back.
        assert_eq!(t.token_for("grant-0123456789abcdef"), None);
        assert_eq!(
            t.renew(Some(CSHARP_TICKET), Some(CSHARP_RENEW_KEY), "tok", None),
            Verdict::Ok
        );
        assert_eq!(
            t.token_for("grant-0123456789abcdef").as_deref(),
            Some("tok")
        );
    }

    #[test]
    fn issue_validate_renew_revoke() {
        let t = tickets();
        let issued = t
            .issue("file-1", "token-1", None)
            .unwrap_or_else(|| unreachable!());
        let check = t.validate(Some(&issued.ticket), Some("file-1"));
        assert_eq!(check.verdict, Verdict::Ok);
        assert_eq!(t.token_for(&check.grant_id).as_deref(), Some("token-1"));
        assert_eq!(
            t.renew(Some(&issued.ticket), Some("wrong"), "token-2", None),
            Verdict::Invalid
        );
        assert_eq!(
            t.renew(
                Some(&issued.ticket),
                Some(&issued.renew_key),
                "token-2",
                None
            ),
            Verdict::Ok
        );
        assert_eq!(t.token_for(&check.grant_id).as_deref(), Some("token-2"));
        assert_eq!(
            t.revoke(Some(&issued.ticket), Some(&issued.renew_key)),
            Verdict::Ok
        );
        assert_eq!(t.token_for(&check.grant_id), None);
        assert!(t.issue("../etc", "t", None).is_none());
        assert_eq!(t.validate(Some("garbage"), None).verdict, Verdict::Invalid);
    }

    #[test]
    fn a_remote_ticket_is_not_a_cast_ticket() {
        let t = tickets();
        let remote = "ZmIyOWVhOWE1MTJlNDIyZjUwZjVjNGNhZmZhMWFiZTJ8NDEwMjQ0NDgwMA.1xWAw5Jj-DXMAN6HDciGuOCEiyN6CRPdT_gkPNg6MIU";
        assert_eq!(t.validate(Some(remote), None).verdict, Verdict::Invalid);
    }
}
