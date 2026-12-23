//! Spotify sign-ins in progress (ADR 20261222-46 §2).
//!
//! The app starts a link and keeps its poll secret; a browser signs in to Spotify and comes back with the
//! link's `state`; the app then collects the connection with the secret. The two can be the same browser or
//! the Android app and the system's browser. In memory only, like the pairings (`auth::pairing`): the
//! service runs one instance, and a restart costs a sign-in in progress.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::b64;
use crate::clock::SharedClock;
use crate::crypto::fixed_time_eq;

/// How long a sign-in may take, in seconds.
pub const TTL_SECONDS: i64 = 600;
const MAX_PENDING: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    /// OAuth's `state`: names the link in Spotify's redirect.
    pub state: String,
    /// The app's proof when it collects. Never in a URL.
    pub poll_secret: String,
    /// `123 456`, shown by the app and by the confirmation page, for the person to compare.
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Collected {
    Pending,
    /// The refresh token and when Spotify issued it. Handed out once.
    Connected {
        refresh_token: String,
        issued_at: i64,
    },
    /// The person said no, or Spotify refused the code.
    Failed(&'static str),
    /// Unknown, expired, another account's, or already collected.
    Expired,
}

enum Stage {
    Waiting,
    /// Spotify's code, held until the person confirms the match code.
    Confirming(String),
    Exchanging,
    Connected {
        refresh_token: String,
        issued_at: i64,
    },
    Failed(&'static str),
}

struct Link {
    secret_hash: [u8; 32],
    user: String,
    match_code: String,
    created: i64,
    stage: Stage,
}

pub struct Links {
    links: Mutex<HashMap<String, Link>>,
    clock: SharedClock,
}

impl Links {
    #[must_use]
    pub fn new(clock: SharedClock) -> Self {
        Self {
            links: Mutex::new(HashMap::new()),
            clock,
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Link>> {
        let mut map = self.links.lock().unwrap_or_else(PoisonError::into_inner);
        let now = self.clock.now().timestamp();
        map.retain(|_, l| now - l.created < TTL_SECONDS);
        map
    }

    /// A new link for the Google account `user`; `None` while too many are pending.
    pub fn start(&self, user: &str) -> Option<Started> {
        let mut map = self.lock();
        if map.len() >= MAX_PENDING {
            return None;
        }
        let started = Started {
            state: random(),
            poll_secret: random(),
            code: match_code(),
        };
        map.insert(
            started.state.clone(),
            Link {
                secret_hash: hash(&started.poll_secret),
                user: user.to_owned(),
                match_code: started.code.clone(),
                created: self.clock.now().timestamp(),
                stage: Stage::Waiting,
            },
        );
        Some(started)
    }

    /// Takes a waiting link for the code exchange. False if there is none.
    pub fn take(&self, state: &str) -> bool {
        match self.lock().get_mut(state) {
            Some(l) if matches!(l.stage, Stage::Waiting) => {
                l.stage = Stage::Exchanging;
                true
            }
            _ => false,
        }
    }

    /// Holds Spotify's code until [`Links::confirm`]; the match code to show.
    pub fn hold(&self, state: &str, code: &str) -> Option<String> {
        let mut map = self.lock();
        let link = map
            .get_mut(state)
            .filter(|l| matches!(l.stage, Stage::Waiting))?;
        link.stage = Stage::Confirming(code.to_owned());
        Some(link.match_code.clone())
    }

    /// The person confirmed: the held code, once.
    pub fn confirm(&self, state: &str) -> Option<String> {
        let mut map = self.lock();
        let link = map
            .get_mut(state)
            .filter(|l| matches!(l.stage, Stage::Confirming(_)))?;
        match std::mem::replace(&mut link.stage, Stage::Exchanging) {
            Stage::Confirming(code) => Some(code),
            _ => None,
        }
    }

    pub fn connected(&self, state: &str, refresh_token: String) {
        let issued_at = self.clock.now().timestamp();
        if let Some(l) = self.lock().get_mut(state) {
            l.stage = Stage::Connected {
                refresh_token,
                issued_at,
            };
        }
    }

    /// Ends a link that is not connected yet.
    pub fn fail(&self, state: &str, reason: &'static str) {
        if let Some(l) = self.lock().get_mut(state)
            && !matches!(l.stage, Stage::Connected { .. })
        {
            l.stage = Stage::Failed(reason);
        }
    }

    /// The app asks, with its secret and its own Google account.
    pub fn collect(&self, poll_secret: &str, user: &str) -> Collected {
        let wanted = hash(poll_secret);
        let mut map = self.lock();
        let Some(state) = map
            .iter()
            .find(|(_, l)| fixed_time_eq(&l.secret_hash, &wanted) && l.user == user)
            .map(|(s, _)| s.clone())
        else {
            return Collected::Expired;
        };
        if map.get(&state).is_some_and(|l| {
            matches!(
                l.stage,
                Stage::Waiting | Stage::Confirming(_) | Stage::Exchanging
            )
        }) {
            return Collected::Pending;
        }
        match map.remove(&state).map(|l| l.stage) {
            Some(Stage::Connected {
                refresh_token,
                issued_at,
            }) => Collected::Connected {
                refresh_token,
                issued_at,
            },
            Some(Stage::Failed(reason)) => Collected::Failed(reason),
            _ => Collected::Expired,
        }
    }
}

fn random() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    b64::encode(&bytes)
}

fn match_code() -> String {
    let n = rand::rngs::OsRng.next_u32() % 1_000_000;
    format!("{:03} {:03}", n / 1000, n % 1000)
}

fn hash(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;

    use chrono::{Duration, TimeZone, Utc};

    use super::*;
    use crate::clock::{Clock, ManualClock};

    fn links() -> (Links, Arc<ManualClock>) {
        let clock = ManualClock::new(Utc.with_ymd_and_hms(2026, 12, 22, 12, 0, 0).unwrap());
        (Links::new(clock.clone()), clock)
    }

    #[test]
    fn a_connection_is_collected_once_by_the_account_that_started_it() {
        let (l, clock) = links();
        let s = l.start("toni").unwrap();
        assert_eq!(l.collect(&s.poll_secret, "toni"), Collected::Pending);
        assert!(l.take(&s.state));
        assert!(!l.take(&s.state), "a state is used once");
        l.connected(&s.state, "rt".into());
        assert_eq!(l.collect(&s.poll_secret, "mallory"), Collected::Expired);
        assert_eq!(l.collect(&s.state, "toni"), Collected::Expired);
        assert_eq!(
            l.collect(&s.poll_secret, "toni"),
            Collected::Connected {
                refresh_token: "rt".into(),
                issued_at: clock.now().timestamp()
            }
        );
        assert_eq!(l.collect(&s.poll_secret, "toni"), Collected::Expired);
    }

    #[test]
    fn a_held_code_waits_for_the_confirmation() {
        let (l, _) = links();
        let s = l.start("toni").unwrap();
        assert_eq!(l.confirm(&s.state), None);
        assert_eq!(l.hold(&s.state, "code"), Some(s.code.clone()));
        assert_eq!(l.hold(&s.state, "other"), None);
        assert!(!l.take(&s.state));
        assert_eq!(l.collect(&s.poll_secret, "toni"), Collected::Pending);
        assert_eq!(l.confirm(&s.state).as_deref(), Some("code"));
        assert_eq!(l.confirm(&s.state), None);
    }

    #[test]
    fn a_refusal_is_reported_and_links_expire() {
        let (l, clock) = links();
        let s = l.start("toni").unwrap();
        l.fail(&s.state, "denied");
        assert_eq!(
            l.collect(&s.poll_secret, "toni"),
            Collected::Failed("denied")
        );
        for _ in 0..MAX_PENDING {
            assert!(l.start("toni").is_some());
        }
        assert!(l.start("toni").is_none());
        clock.advance(Duration::seconds(TTL_SECONDS));
        assert!(l.start("toni").is_some());
    }
}
