//! Bandcamp, fetched only when Toni acts (`BandcampSource.cs`). Pages are cached in memory.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, Duration, Utc};
use url::Url;

use super::bandcamp_parser::{self, Release, ReleaseRef};
use super::bandcamp_urls;
use super::fetcher::{FetchError, PoliteFetcher};
use crate::clock::SharedClock;

/// A label's release list barely changes within a day.
pub const MUSIC_PAGE_TTL: Duration = Duration::hours(24);
/// Release metadata. Its stream URLs expire sooner; see [`STREAM_MARGIN`].
pub const RELEASE_TTL: Duration = Duration::days(7);
/// A stream URL is used only while it has at least this long left.
pub const STREAM_MARGIN: Duration = Duration::hours(1);
const MAX_CACHED: usize = 2000;

type Cache<T> = Mutex<HashMap<String, (Arc<T>, DateTime<Utc>)>>;

pub struct BandcampSource {
    pub fetcher: PoliteFetcher,
    clock: SharedClock,
    music: Cache<Vec<ReleaseRef>>,
    releases: Cache<Release>,
}

impl BandcampSource {
    #[must_use]
    pub fn new(fetcher: PoliteFetcher, clock: SharedClock) -> Self {
        Self {
            fetcher,
            clock,
            music: Mutex::default(),
            releases: Mutex::default(),
        }
    }

    pub async fn list_releases(
        &self,
        music_page: &str,
        refresh: bool,
    ) -> Result<Arc<Vec<ReleaseRef>>, FetchError> {
        let now = self.clock.now();
        if !refresh
            && let Some((items, at)) = lock(&self.music).get(music_page)
            && now - *at < MUSIC_PAGE_TTL
        {
            return Ok(items.clone());
        }
        let url = parse(music_page)?;
        let html = self.fetcher.get_string(&url).await?;
        let items = Arc::new(bandcamp_parser::parse_music_page(&html, &url));
        let mut cache = lock(&self.music);
        trim(&mut cache);
        cache.insert(music_page.to_owned(), (items.clone(), now));
        Ok(items)
    }

    /// `need_streams`: the caller is about to play, so a cached page whose streams are near expiry is fetched again.
    pub async fn get_release(
        &self,
        release_page: &str,
        need_streams: bool,
    ) -> Result<Option<Arc<Release>>, FetchError> {
        let now = self.clock.now();
        if let Some((release, at)) = lock(&self.releases).get(release_page)
            && now - *at < RELEASE_TTL
            && (!need_streams || streams_fresh(release, now))
        {
            return Ok(Some(release.clone()));
        }
        let url = parse(release_page)?;
        let html = self.fetcher.get_string(&url).await?;
        let Some(release) = bandcamp_parser::parse_release(&html, &url) else {
            return Ok(None);
        };
        let release = Arc::new(release);
        let mut cache = lock(&self.releases);
        trim(&mut cache);
        cache.insert(release_page.to_owned(), (release.clone(), now));
        Ok(Some(release))
    }

    /// The current stream URL of one track, or `None` if the release has no playable stream for it.
    pub async fn stream_url(
        &self,
        release_page: &str,
        track_id: i64,
    ) -> Result<Option<String>, FetchError> {
        let release = self.get_release(release_page, true).await?;
        Ok(release
            .and_then(|r| {
                r.tracks
                    .iter()
                    .find(|t| t.track_id == track_id)
                    .and_then(|t| t.stream_url.clone())
            })
            .filter(|url| bandcamp_urls::is_stream_url(Some(url))))
    }
}

fn parse(page: &str) -> Result<Url, FetchError> {
    Url::parse(page).map_err(|_| FetchError::Transport("not a URL".into()))
}

fn streams_fresh(release: &Release, now: DateTime<Utc>) -> bool {
    release
        .tracks
        .iter()
        .filter(|t| t.stream_url.is_some())
        .all(|t| {
            t.stream_expires
                .is_some_and(|exp| exp - now > STREAM_MARGIN)
        })
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Crude but bounded: one user never gets near this; a runaway client cannot grow memory.
fn trim<T>(cache: &mut HashMap<String, T>) {
    if cache.len() < MAX_CACHED {
        return;
    }
    let drop: Vec<String> = cache.keys().take(MAX_CACHED / 4).cloned().collect();
    for k in drop {
        cache.remove(&k);
    }
}
