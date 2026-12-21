//! Device pairing (ADR 20261220-52, amendment 2026-12-21): a TV, phone or car that cannot get Drive
//! access from Google itself borrows a signed-in browser's grant.
//!
//! The device starts a pairing and shows its code (and a QR code of `/pair?code=…`). Someone signed
//! in on the website opens that page and approves; the server then hands the device a device session
//! sealed around the browser session's refresh token, issued to the web client. The device polls with
//! a secret it never shows, so the code on its screen is not enough to collect the session.
//!
//! Pending pairings live in this process only: the service runs with `max-instances=1`, as the remote
//! hub does, and a restart only costs a pairing in progress.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::b64;
use crate::clock::SharedClock;

/// How long a code stays valid, in seconds.
pub const TTL_SECONDS: i64 = 600;
/// How often a device should poll, in seconds.
pub const POLL_INTERVAL_SECONDS: i64 = 3;
/// Pending pairings at once; more is a flood, not a household.
const MAX_PENDING: usize = 64;
/// No vowels (no words), no 0/O, 1/I: 28 symbols, 8 of them ≈ 38 bits.
const ALPHABET: &[u8] = b"BCDFGHJKLMNPQRSTVWXZ23456789";
const CODE_LENGTH: usize = 8;
const MAX_NAME: usize = 40;

/// What `start` hands the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    /// `XXXX-XXXX`, for the screen and the QR code.
    pub code: String,
    /// For the device's polls only; never shown.
    pub poll_secret: String,
}

/// The outcome of a poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Poll {
    Pending,
    /// The browser session's refresh token; the pairing is gone once taken.
    Approved(String),
    /// Unknown, expired or already collected.
    Expired,
}

/// The outcome of an approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Approval {
    /// The device's name as it gave it.
    Approved(String),
    Unknown,
}

struct Pending {
    secret_hash: [u8; 32],
    created: i64,
    name: String,
    approved: Option<String>,
}

pub struct Pairings {
    pending: Mutex<HashMap<String, Pending>>,
    clock: SharedClock,
}

impl Pairings {
    #[must_use]
    pub fn new(clock: SharedClock) -> Self {
        Self {
            pending: Mutex::new(HashMap::new()),
            clock,
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Pending>> {
        let mut map = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let now = self.clock.now().timestamp();
        map.retain(|_, p| now - p.created < TTL_SECONDS);
        map
    }

    /// A new pairing, or `None` while too many are pending.
    pub fn start(&self, name: &str) -> Option<Started> {
        let mut map = self.lock();
        if map.len() >= MAX_PENDING {
            return None;
        }
        let mut rng = rand::rngs::OsRng;
        let code = loop {
            let mut bytes = [0u8; CODE_LENGTH];
            rng.fill_bytes(&mut bytes);
            // 256 is not a multiple of 28; the bias is under 4 % per symbol and harmless for a 10-minute code.
            let code: String = bytes
                .iter()
                .map(|b| char::from(ALPHABET[usize::from(*b) % ALPHABET.len()]))
                .collect();
            if !map.contains_key(&code) {
                break code;
            }
        };
        let mut secret = [0u8; 32];
        rng.fill_bytes(&mut secret);
        let poll_secret = b64::encode(&secret);
        map.insert(
            code.clone(),
            Pending {
                secret_hash: hash(&poll_secret),
                created: self.clock.now().timestamp(),
                name: clean_name(name),
                approved: None,
            },
        );
        Some(Started {
            code: display(&code),
            poll_secret,
        })
    }

    /// The signed-in browser says yes to `code`, with its session's refresh token.
    pub fn approve(&self, code: &str, refresh_token: &str) -> Approval {
        let Some(code) = normalize(code) else {
            return Approval::Unknown;
        };
        let mut map = self.lock();
        match map.get_mut(&code) {
            Some(p) if p.approved.is_none() => {
                p.approved = Some(refresh_token.to_owned());
                Approval::Approved(p.name.clone())
            }
            _ => Approval::Unknown,
        }
    }

    /// The device asks whether it has been approved. An approval is handed out once.
    pub fn poll(&self, poll_secret: &str) -> Poll {
        let wanted = hash(poll_secret);
        let mut map = self.lock();
        let Some(code) = map
            .iter()
            .find(|(_, p)| constant_eq(&p.secret_hash, &wanted))
            .map(|(c, _)| c.clone())
        else {
            return Poll::Expired;
        };
        if map.get(&code).is_some_and(|p| p.approved.is_none()) {
            return Poll::Pending;
        }
        match map.remove(&code).and_then(|p| p.approved) {
            Some(rt) => Poll::Approved(rt),
            None => Poll::Expired,
        }
    }
}

/// `abcd-efgh`, `ABCDEFGH` or ` abcd efgh ` → `ABCDEFGH`; `None` unless 8 symbols of the alphabet.
#[must_use]
pub fn normalize(input: &str) -> Option<String> {
    let code: String = input
        .chars()
        .filter(|c| !matches!(c, '-' | ' '))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (code.len() == CODE_LENGTH && code.bytes().all(|b| ALPHABET.contains(&b))).then_some(code)
}

/// `ABCDEFGH` → `ABCD-EFGH`.
#[must_use]
pub fn display(code: &str) -> String {
    let (a, b) = code.split_at(code.len() / 2);
    format!("{a}-{b}")
}

fn clean_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.' | '\''))
        .take(MAX_NAME)
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "A device".to_owned()
    } else {
        cleaned.to_owned()
    }
}

fn hash(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

fn constant_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;

    use chrono::{Duration, TimeZone, Utc};

    use super::*;
    use crate::clock::ManualClock;

    fn pairings() -> (Pairings, Arc<ManualClock>) {
        let clock = ManualClock::new(Utc.with_ymd_and_hms(2026, 12, 21, 12, 0, 0).unwrap());
        (Pairings::new(clock.clone()), clock)
    }

    #[test]
    fn approve_then_poll_hands_out_the_token_once() {
        let (p, _) = pairings();
        let s = p.start("Bravia").unwrap();
        assert_eq!(p.poll(&s.poll_secret), Poll::Pending);
        assert_eq!(
            p.approve(&s.code, "rt-1"),
            Approval::Approved("Bravia".into())
        );
        assert_eq!(p.poll(&s.poll_secret), Poll::Approved("rt-1".into()));
        assert_eq!(p.poll(&s.poll_secret), Poll::Expired);
    }

    #[test]
    fn the_code_alone_collects_nothing() {
        let (p, _) = pairings();
        let s = p.start("TV").unwrap();
        p.approve(&s.code, "rt");
        assert_eq!(p.poll(&s.code), Poll::Expired);
        assert_eq!(p.poll("not-the-secret"), Poll::Expired);
    }

    #[test]
    fn a_code_is_approved_once() {
        let (p, _) = pairings();
        let s = p.start("TV").unwrap();
        assert!(matches!(p.approve(&s.code, "rt-a"), Approval::Approved(_)));
        assert_eq!(p.approve(&s.code, "rt-b"), Approval::Unknown);
        assert_eq!(p.poll(&s.poll_secret), Poll::Approved("rt-a".into()));
    }

    #[test]
    fn codes_expire() {
        let (p, clock) = pairings();
        let s = p.start("TV").unwrap();
        clock.advance(Duration::seconds(TTL_SECONDS));
        assert_eq!(p.approve(&s.code, "rt"), Approval::Unknown);
        assert_eq!(p.poll(&s.poll_secret), Poll::Expired);
    }

    #[test]
    fn the_pending_set_is_bounded() {
        let (p, clock) = pairings();
        for _ in 0..MAX_PENDING {
            assert!(p.start("x").is_some());
        }
        assert!(p.start("x").is_none());
        clock.advance(Duration::seconds(TTL_SECONDS));
        assert!(p.start("x").is_some());
    }

    #[test]
    fn codes_are_typed_loosely() {
        for (input, want) in [
            ("bcdf-ghjk", Some("BCDFGHJK")),
            (" BCDF GHJK ", Some("BCDFGHJK")),
            ("BCDFGHJK", Some("BCDFGHJK")),
            ("BCDF-GHJ", None),
            ("BCDF-GHJA", None),
            ("BCDF-GHJ0", None),
            ("", None),
        ] {
            assert_eq!(normalize(input).as_deref(), want, "{input:?}");
        }
        let (p, _) = pairings();
        let s = p.start("TV").unwrap();
        assert_eq!(s.code.len(), 9);
        assert!(matches!(
            p.approve(&s.code.to_lowercase().replace('-', " "), "rt"),
            Approval::Approved(_)
        ));
    }

    #[test]
    fn names_are_cleaned() {
        for (input, want) in [
            ("Living room TV", "Living room TV"),
            ("<script>x</script>", "scriptxscript"),
            ("   ", "A device"),
            ("Polestar 2 – car", "Polestar 2  car"),
        ] {
            assert_eq!(clean_name(input), want, "{input:?}");
        }
        assert_eq!(clean_name(&"a".repeat(100)).len(), MAX_NAME);
    }
}
