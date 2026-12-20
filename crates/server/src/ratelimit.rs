//! The `auth` rate-limit policy: a fixed window of one minute per client address, sized by
//! `AuthSession:RateLimitPerMinute` (30), no queue, `429` when spent. It runs before the handler,
//! as ASP.NET's limiter did, so a refused request never reaches the origin checks.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::web::client_ip;

const WINDOW: Duration = Duration::from_secs(60);
const MAX_PARTITIONS: usize = 10_000;

pub struct RateLimiter {
    per_window: u32,
    windows: Mutex<HashMap<String, (Instant, u32)>>,
}

impl RateLimiter {
    #[must_use]
    pub fn new(per_minute: u32) -> Self {
        Self {
            per_window: per_minute,
            windows: Mutex::new(HashMap::new()),
        }
    }

    /// Takes a permit for this partition; `false` when the window is spent.
    pub fn try_acquire(&self, partition: &str) -> bool {
        let now = Instant::now();
        let mut windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
        if windows.len() >= MAX_PARTITIONS {
            windows.retain(|_, (start, _)| now.duration_since(*start) < WINDOW);
        }
        let slot = windows.entry(partition.to_owned()).or_insert((now, 0));
        if now.duration_since(slot.0) >= WINDOW {
            *slot = (now, 0);
        }
        if slot.1 >= self.per_window {
            return false;
        }
        slot.1 += 1;
        true
    }
}

pub async fn limit(
    State(limiter): State<Arc<RateLimiter>>,
    request: Request<Body>,
    next: Next,
) -> Response {
    if limiter.try_acquire(&client_ip(&request)) {
        next.run(request).await
    } else {
        StatusCode::TOO_MANY_REQUESTS.into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_window_per_partition() {
        let l = RateLimiter::new(2);
        assert!(l.try_acquire("a"));
        assert!(l.try_acquire("a"));
        assert!(!l.try_acquire("a"));
        assert!(l.try_acquire("b"));
    }
}
