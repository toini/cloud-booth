//! Every outbound request to one store goes through here (`PoliteFetcher.cs`, ADR 20261025-54
//! decision 1): one at a time, at least `min_spacing` apart, at most `daily_cap` per UTC day, with an
//! honest User-Agent. Callers wait their turn; only the daily cap refuses.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use http::header;
use url::Url;

use crate::clock::SharedClock;
use crate::transport::{BoxFuture, OutRequest, SharedTransport, TransportError};

pub const USER_AGENT: &str =
    "traktor-google-drive/1.0 (+https://github.com/toini/traktor-google-drive)";

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    /// The daily cap is spent (`FetchCapException`).
    #[error("{0}")]
    Cap(String),
    /// The store answered with an error (`FetchFailedException`).
    #[error("{message}")]
    Failed { status: u16, message: String },
    /// No answer (`HttpRequestException`).
    #[error("{0}")]
    Transport(String),
    /// Timed out (`TaskCanceledException`).
    #[error("timed out")]
    Timeout,
    /// The answer was not the JSON expected (`JsonException`).
    #[error("unreadable")]
    Unreadable,
}

impl From<TransportError> for FetchError {
    fn from(e: TransportError) -> Self {
        match e {
            TransportError::Timeout => Self::Timeout,
            TransportError::Failed(m) => Self::Transport(m),
        }
    }
}

pub type Delay = Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>;

struct Counters {
    last: Option<DateTime<Utc>>,
    day: Option<NaiveDate>,
    today: u32,
}

pub struct PoliteFetcher {
    transport: SharedTransport,
    clock: SharedClock,
    delay: Delay,
    gate: tokio::sync::Mutex<()>,
    counters: Mutex<Counters>,
    pub min_spacing: Duration,
    pub daily_cap: u32,
    accept: String,
    authorization: Option<String>,
}

impl PoliteFetcher {
    #[must_use]
    pub fn new(
        transport: SharedTransport,
        clock: SharedClock,
        min_spacing: Duration,
        daily_cap: u32,
    ) -> Self {
        Self {
            transport,
            clock,
            delay: Arc::new(|wait| Box::pin(tokio::time::sleep(wait))),
            gate: tokio::sync::Mutex::new(()),
            counters: Mutex::new(Counters {
                last: None,
                day: None,
                today: 0,
            }),
            min_spacing,
            daily_cap,
            accept: "text/html".into(),
            authorization: None,
        }
    }

    /// What to ask for: Bandcamp pages are HTML, Discogs and SoundCloud oEmbed JSON.
    #[must_use]
    pub fn with_accept(mut self, accept: &str) -> Self {
        self.accept = accept.to_owned();
        self
    }

    /// An optional Authorization header (a Discogs personal token).
    #[must_use]
    pub fn with_authorization(mut self, authorization: Option<String>) -> Self {
        self.authorization = authorization;
        self
    }

    /// Replaces the wait (tests advance a fake clock instead of sleeping).
    #[must_use]
    pub fn with_delay(mut self, delay: Delay) -> Self {
        self.delay = delay;
        self
    }

    /// Requests made today (UTC).
    #[must_use]
    pub fn used_today(&self) -> u32 {
        let today = self.clock.now().date_naive();
        let c = self.counters.lock().unwrap_or_else(PoisonError::into_inner);
        if c.day == Some(today) { c.today } else { 0 }
    }

    pub async fn get_string(&self, url: &Url) -> Result<String, FetchError> {
        let _turn = self.gate.lock().await;
        let host = url.host_str().unwrap_or("");
        let wait = {
            let now = self.clock.now();
            let today = now.date_naive();
            let mut c = self.counters.lock().unwrap_or_else(PoisonError::into_inner);
            if c.day != Some(today) {
                c.day = Some(today);
                c.today = 0;
            }
            if c.today >= self.daily_cap {
                return Err(FetchError::Cap(format!(
                    "Daily cap of {} requests to {host} reached",
                    self.daily_cap
                )));
            }
            c.last.and_then(|last| {
                let spacing = chrono::Duration::from_std(self.min_spacing).ok()?;
                (last + spacing - now)
                    .to_std()
                    .ok()
                    .filter(|w| !w.is_zero())
            })
        };
        if let Some(wait) = wait {
            (self.delay)(wait).await;
        }
        let count = {
            let mut c = self.counters.lock().unwrap_or_else(PoisonError::into_inner);
            c.today += 1;
            c.last = Some(self.clock.now());
            c.today
        };

        let mut request = OutRequest::get(url.as_str())
            .header(header::USER_AGENT, USER_AGENT)
            .header(header::ACCEPT, &self.accept);
        if let Some(auth) = &self.authorization {
            request = request.header(header::AUTHORIZATION, auth);
        }
        let response = self.transport.send(request).await?;
        // Path only: these are public catalogue pages, but nothing else belongs in a log.
        tracing::info!(
            host,
            path = url.path(),
            status = response.status.as_u16(),
            today = count,
            "Fetched"
        );
        if !response.status.is_success() {
            let status = response.status.as_u16();
            return Err(FetchError::Failed {
                status,
                message: format!("{host} answered {status}"),
            });
        }
        Ok(response.text().await?)
    }
}
