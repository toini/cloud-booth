//! The sealed refresh token (ADR 20261101-38 §3), byte-compatible with `SessionCookie.cs`, and the
//! device session that reuses it (ADR 20261220-52 §2).
//!
//! AES-256-GCM under a key derived with HKDF-SHA256 from `AuthSession:CookieSecret` (empty salt, info
//! `traktor-google-drive/session-cookie/v1/key`). The value is `{version}.{kid}.{base64url(nonce ‖
//! ciphertext ‖ tag)}`; `kid` is the first 4 bytes of HKDF with info `…/v1/kid`, as lowercase hex.
//! The associated data is `{version}.{kid}.{name}`: `s1.{kid}.tgd_session` for the cookie and
//! `d1.{kid}.device_session` for a device session, so neither opens as the other.
//! The plaintext is `{"rt":"…","iat":…}` (a device session adds `"cid"`, the OAuth client it was issued to).

use std::collections::HashMap;

use aes_gcm::aead::{Aead, KeyInit, Payload as AeadPayload};
use aes_gcm::{Aes256Gcm, Nonce};
use chrono::{DateTime, Duration, Utc};
use hkdf::Hkdf;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::{b64, config::utf16_len};

pub const COOKIE_NAME: &str = "tgd_session";
pub const COOKIE_PATH: &str = "/api/";
/// About six months, renewed on every token request (sliding).
pub const LIFETIME_DAYS: i64 = 180;
/// Browsers cap a cookie at ~4 KB; anything longer is not ours.
const MAX_VALUE_LENGTH: usize = 3800;
const NONCE_SIZE: usize = 12;
const TAG_SIZE: usize = 16;
// The project's old name stays in these: a new string derives new keys, which signs everyone out (ADR 20261224-58).
const KEY_INFO: &[u8] = b"traktor-google-drive/session-cookie/v1/key";
const KID_INFO: &[u8] = b"traktor-google-drive/session-cookie/v1/kid";

/// What the seal holds. Only the server ever sees it opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payload {
    pub refresh_token: String,
    pub issued_at: i64,
    /// The OAuth client the refresh token belongs to; device sessions only.
    pub client_id: Option<String>,
    /// The Google account a Spotify connection belongs to (ADR 20261222-46); `None` in the others.
    pub user: Option<String>,
}

impl Payload {
    #[must_use]
    pub fn new(refresh_token: impl Into<String>, issued_at: i64) -> Self {
        Self {
            refresh_token: refresh_token.into(),
            issued_at,
            client_id: None,
            user: None,
        }
    }
}

#[derive(Serialize)]
struct WireOut<'a> {
    rt: &'a str,
    iat: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cid: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usr: Option<&'a str>,
}

#[derive(Deserialize)]
struct WireIn {
    rt: Option<String>,
    #[serde(default)]
    iat: i64,
    #[serde(default)]
    cid: Option<String>,
    #[serde(default)]
    usr: Option<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("A cookie secret must be at least 32 characters")]
pub struct SecretTooShort;

/// Derives `(kid, key)` from a secret, as `SessionCookie.Derive`.
pub fn derive(secret: &str) -> Result<(String, [u8; 32]), SecretTooShort> {
    if utf16_len(secret) < 32 {
        return Err(SecretTooShort);
    }
    let hk = Hkdf::<Sha256>::new(Some(&[]), secret.as_bytes());
    let mut key = [0u8; 32];
    let mut kid = [0u8; 4];
    // Both lengths are far below HKDF's limit, so expand cannot fail.
    hk.expand(KEY_INFO, &mut key).map_err(|_| SecretTooShort)?;
    hk.expand(KID_INFO, &mut kid).map_err(|_| SecretTooShort)?;
    Ok((hex::encode(kid), key))
}

pub struct Sealer {
    version: &'static str,
    name: &'static str,
    current_kid: String,
    current_key: [u8; 32],
    all: HashMap<String, [u8; 32]>,
}

impl Sealer {
    /// The `tgd_session` cookie: `s1.`.
    pub fn cookie(current: &str, previous: &[String]) -> Result<Self, SecretTooShort> {
        Self::new("s1", COOKIE_NAME, current, previous)
    }

    /// A device session: `d1.`, under the same keys.
    pub fn device(current: &str, previous: &[String]) -> Result<Self, SecretTooShort> {
        Self::new("d1", "device_session", current, previous)
    }

    /// The Spotify session a browser or device held until 2026-12-26 (ADR 20261222-46). Only opened, never made.
    pub fn spotify_device(current: &str, previous: &[String]) -> Result<Self, SecretTooShort> {
        Self::new("p1", "spotify_session", current, previous)
    }

    /// A person's Spotify connection as the server stores it (ADR 20261222-46, amendment 2026-12-26).
    pub fn spotify(current: &str, previous: &[String]) -> Result<Self, SecretTooShort> {
        Self::new("p2", "spotify_connection", current, previous)
    }

    fn new(
        version: &'static str,
        name: &'static str,
        current: &str,
        previous: &[String],
    ) -> Result<Self, SecretTooShort> {
        let (current_kid, current_key) = derive(current)?;
        let mut all = HashMap::from([(current_kid.clone(), current_key)]);
        for secret in previous {
            let (kid, key) = derive(secret)?;
            all.entry(kid).or_insert(key);
        }
        Ok(Self {
            version,
            name,
            current_kid,
            current_key,
            all,
        })
    }

    #[must_use]
    pub fn current_key_id(&self) -> &str {
        &self.current_kid
    }

    #[must_use]
    pub fn protect(&self, payload: &Payload) -> String {
        let mut nonce = [0u8; NONCE_SIZE];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        self.protect_with_nonce(payload, nonce)
    }

    fn protect_with_nonce(&self, payload: &Payload, nonce: [u8; NONCE_SIZE]) -> String {
        let wire = WireOut {
            rt: &payload.refresh_token,
            iat: payload.issued_at,
            cid: payload.client_id.as_deref(),
            usr: payload.user.as_deref(),
        };
        let plaintext = serde_json::to_vec(&wire).unwrap_or_default();
        let aad = self.aad(&self.current_kid);
        let cipher = Aes256Gcm::new(&self.current_key.into());
        // Encryption only fails on inputs far larger than a cookie.
        let sealed = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                AeadPayload {
                    msg: &plaintext,
                    aad: aad.as_bytes(),
                },
            )
            .unwrap_or_default();
        let mut bytes = Vec::with_capacity(NONCE_SIZE + sealed.len());
        bytes.extend_from_slice(&nonce);
        bytes.extend_from_slice(&sealed);
        format!(
            "{}.{}.{}",
            self.version,
            self.current_kid,
            b64::encode(&bytes)
        )
    }

    /// The payload, or `None` for anything forged, tampered, truncated or sealed under an unknown key.
    #[must_use]
    pub fn unprotect(&self, value: Option<&str>) -> Option<Payload> {
        let value = value.filter(|v| !v.is_empty() && v.len() <= MAX_VALUE_LENGTH)?;
        let parts: Vec<&str> = value.split('.').collect();
        if parts.len() != 3 || parts[0] != self.version {
            return None;
        }
        let key = self.all.get(parts[1])?;
        let sealed = b64::decode(parts[2])?;
        if sealed.len() <= NONCE_SIZE + TAG_SIZE {
            return None;
        }
        let (nonce, rest) = sealed.split_at(NONCE_SIZE);
        let aad = self.aad(parts[1]);
        let plaintext = Aes256Gcm::new(key.into())
            .decrypt(
                Nonce::from_slice(nonce),
                AeadPayload {
                    msg: rest,
                    aad: aad.as_bytes(),
                },
            )
            .ok()?;
        let wire: WireIn = serde_json::from_slice(&plaintext).ok()?;
        let rt = wire.rt.filter(|rt| !rt.is_empty())?;
        Some(Payload {
            refresh_token: rt,
            issued_at: wire.iat,
            client_id: wire.cid,
            user: wire.usr,
        })
    }

    /// True when the value was sealed under an older key and should be resealed.
    #[must_use]
    pub fn is_stale(&self, value: &str) -> bool {
        !value.starts_with(&format!("{}.{}.", self.version, self.current_kid))
    }

    fn aad(&self, kid: &str) -> String {
        format!("{}.{kid}.{}", self.version, self.name)
    }
}

/// `Set-Cookie` for a sealed session, as ASP.NET wrote it from `SessionCookie.Options`.
#[must_use]
pub fn set_cookie(value: &str, now: DateTime<Utc>) -> String {
    let expires = now + Duration::days(LIFETIME_DAYS);
    format!(
        "{COOKIE_NAME}={value}; expires={}; max-age={}; path={COOKIE_PATH}; secure; samesite=strict; httponly",
        http_date(expires),
        LIFETIME_DAYS * 86_400
    )
}

/// `Set-Cookie` that clears it (`SessionCookie.Deleted`).
#[must_use]
pub fn deleted_cookie() -> String {
    format!(
        "{COOKIE_NAME}=; expires=Thu, 01 Jan 1970 00:00:00 GMT; max-age=0; path={COOKIE_PATH}; secure; samesite=strict; httponly"
    )
}

pub(crate) fn http_date(at: DateTime<Utc>) -> String {
    at.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const SECRET: &str = "a-cookie-secret-that-is-at-least-32-characters";
    const NEW_SECRET: &str = "a-different-cookie-secret-also-32-characters-long";

    /// Computed by the C# algorithm (BCL `HKDF`, `AesGcm`, `JsonSerializer`) with a fixed nonce 00..0b.
    const CSHARP_KID: &str = "5b7f7fed";
    const CSHARP_KEY: &str = "bfb2f57ecf74ca4f71f4803374d39a1447d33d4e5070b5553ccfeb826757202f";
    const CSHARP_COOKIE: &str = "s1.5b7f7fed.AAECAwQFBgcICQoLL_FnM8JgRn-ZhJCQdB7W1mFLeJrYfYWJHzzW7_XH3ZQZ3yYUh_XWOQcom961sdv8ZRLyKzwYBfCW4v-NKFk3hQ";

    #[test]
    fn derives_the_same_kid_and_key_as_csharp() {
        let (kid, key) = derive(SECRET).unwrap();
        assert_eq!(kid, CSHARP_KID);
        assert_eq!(hex::encode(key), CSHARP_KEY);
    }

    #[test]
    fn opens_a_cookie_sealed_by_the_csharp_server() {
        let cookie = Sealer::cookie(SECRET, &[]).unwrap();
        assert_eq!(
            cookie.unprotect(Some(CSHARP_COOKIE)),
            Some(Payload::new("1//refresh-token-value", 1_700_000_000))
        );
    }

    #[test]
    fn seals_byte_for_byte_what_csharp_seals_given_the_same_nonce() {
        let cookie = Sealer::cookie(SECRET, &[]).unwrap();
        let nonce: [u8; 12] = std::array::from_fn(|i| u8::try_from(i).unwrap());
        assert_eq!(
            cookie.protect_with_nonce(
                &Payload::new("1//refresh-token-value", 1_700_000_000),
                nonce
            ),
            CSHARP_COOKIE
        );
    }

    #[test]
    fn round_trips_without_the_token_appearing_in_the_value() {
        let cookie = Sealer::cookie(SECRET, &[]).unwrap();
        let value = cookie.protect(&Payload::new("1//refresh-token-value", 1_700_000_000));
        assert!(!value.contains("refresh-token-value"));
        assert!(value.starts_with(&format!("s1.{}.", cookie.current_key_id())));
        assert_eq!(
            cookie.unprotect(Some(&value)),
            Some(Payload::new("1//refresh-token-value", 1_700_000_000))
        );
    }

    #[test]
    fn two_seals_of_the_same_payload_differ() {
        let cookie = Sealer::cookie(SECRET, &[]).unwrap();
        let p = Payload::new("rt", 1);
        assert_ne!(cookie.protect(&p), cookie.protect(&p));
    }

    #[test]
    fn any_flipped_character_is_rejected() {
        let cookie = Sealer::cookie(SECRET, &[]).unwrap();
        let value = cookie.protect(&Payload::new("rt-toni", 1));
        let dot = value.rfind('.').unwrap();
        let (prefix, body) = value.split_at(dot + 1);
        for i in 0..body.len() {
            let c = if &body[i..=i] == "A" { "B" } else { "A" };
            let tampered = format!("{prefix}{}{c}{}", &body[..i], &body[i + 1..]);
            assert_eq!(cookie.unprotect(Some(&tampered)), None, "position {i}");
        }
    }

    #[test]
    fn garbage_is_rejected() {
        let cookie = Sealer::cookie(SECRET, &[]).unwrap();
        for v in [
            None,
            Some(""),
            Some("garbage"),
            Some("s1.deadbeef.AAAA"),
            Some("s1.."),
            Some("s2.x.y"),
            Some("s1.deadbeef.!!!not-base64!!!"),
        ] {
            assert_eq!(cookie.unprotect(v), None, "{v:?}");
        }
    }

    #[test]
    fn a_swapped_key_id_fails_the_tag() {
        let cookie = Sealer::cookie(SECRET, &[NEW_SECRET.to_owned()]).unwrap();
        let value = cookie.protect(&Payload::new("rt", 1));
        let other = derive(NEW_SECRET).unwrap().0;
        let swapped = value.replace(
            &format!(".{}.", cookie.current_key_id()),
            &format!(".{other}."),
        );
        assert_eq!(cookie.unprotect(Some(&swapped)), None);
    }

    #[test]
    fn another_secret_cannot_open_it() {
        let value = Sealer::cookie(SECRET, &[])
            .unwrap()
            .protect(&Payload::new("rt", 1));
        assert_eq!(
            Sealer::cookie(NEW_SECRET, &[])
                .unwrap()
                .unprotect(Some(&value)),
            None
        );
    }

    #[test]
    fn rotation_opens_old_cookies_and_reseals_under_the_new_key() {
        let old = Sealer::cookie(SECRET, &[])
            .unwrap()
            .protect(&Payload::new("rt", 1));
        let rotated = Sealer::cookie(NEW_SECRET, &[SECRET.to_owned()]).unwrap();
        assert_eq!(
            rotated
                .unprotect(Some(&old))
                .map(|p| p.refresh_token)
                .as_deref(),
            Some("rt")
        );
        assert!(rotated.is_stale(&old));
        let resealed = rotated.protect(&Payload::new("rt", 1));
        assert!(!rotated.is_stale(&resealed));
        assert_eq!(
            Sealer::cookie(NEW_SECRET, &[])
                .unwrap()
                .unprotect(Some(&old)),
            None
        );
    }

    #[test]
    fn the_key_is_derived_never_the_raw_secret() {
        let (_, key) = derive(SECRET).unwrap();
        assert_ne!(&SECRET.as_bytes()[..32], &key[..]);
    }

    #[test]
    fn a_short_secret_is_refused() {
        assert!(Sealer::cookie("too-short", &[]).is_err());
    }

    #[test]
    fn a_device_session_and_a_cookie_never_open_as_each_other() {
        let cookie = Sealer::cookie(SECRET, &[]).unwrap();
        let device = Sealer::device(SECRET, &[]).unwrap();
        let mut payload = Payload::new("rt", 1);
        payload.client_id = Some("android-client".into());
        let d = device.protect(&payload);
        assert!(d.starts_with("d1."));
        assert_eq!(device.unprotect(Some(&d)), Some(payload));
        assert_eq!(cookie.unprotect(Some(&d)), None);
        let c = cookie.protect(&Payload::new("rt", 1));
        assert_eq!(device.unprotect(Some(&c)), None);
        // Relabelled, the associated data no longer matches.
        assert_eq!(device.unprotect(Some(&c.replacen("s1.", "d1.", 1))), None);
        assert_eq!(cookie.unprotect(Some(&d.replacen("d1.", "s1.", 1))), None);
    }

    #[test]
    fn set_cookie_is_httponly_secure_strict_and_scoped_to_api() {
        let header = set_cookie("v", Utc::now());
        assert!(header.starts_with("tgd_session=v; expires="));
        for part in [
            "max-age=15552000",
            "path=/api/",
            "secure",
            "samesite=strict",
            "httponly",
        ] {
            assert!(header.contains(part), "{part}");
        }
        assert!(deleted_cookie().contains("expires=Thu, 01 Jan 1970"));
    }
}
