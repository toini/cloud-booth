//! SoundCloud as a fallback player (`SoundCloudSource.cs`, ADR 20261025-54 "Crates"): only the
//! official oEmbed endpoint, only on Toni's action, at most a few permalink guesses at a time.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, PoisonError};

use chrono::{DateTime, Duration, Utc};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;
use url::Url;

use super::discogs::{self, BANDCAMP_LINK, bandcamp_pages, escape_data};
use super::fetcher::{FetchError, PoliteFetcher};
use crate::clock::SharedClock;
use crate::re;

/// A track that SoundCloud's oEmbed endpoint confirmed exists and is embeddable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SoundCloudTrack {
    pub url: String,
    pub title: String,
    pub author: Option<String>,
    pub track_id: Option<i64>,
    /// Bandcamp pages the uploader put in the description (a buy link, usually).
    pub bandcamp_urls: Vec<String>,
}

static PART: LazyLock<Regex> = LazyLock::new(|| re("^[a-z0-9][a-z0-9_-]{0,99}$"));
static DASHES: LazyLock<Regex> = LazyLock::new(|| re("-+"));
static TITLE_NOISE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\((?:original mix|truncated)\)"));
static COMMA: LazyLock<Regex> = LazyLock::new(|| re(r"\s*,\s*"));
static BRACKET_TAIL: LazyLock<Regex> = LazyLock::new(|| re(r"\(.*$"));
static TRACK_ID: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)tracks(?:%2F|/)(\d+)"));

const RESERVED_USERS: [&str; 21] = [
    "discover",
    "search",
    "you",
    "stream",
    "upload",
    "charts",
    "pages",
    "settings",
    "messages",
    "notifications",
    "feed",
    "mobile",
    "terms-of-use",
    "jobs",
    "pro",
    "oembed",
    "tags",
    "people",
    "signin",
    "logout",
    "imprint",
];
const RESERVED_TRACKS: [&str; 10] = [
    "sets",
    "tracks",
    "likes",
    "reposts",
    "albums",
    "popular-tracks",
    "following",
    "followers",
    "comments",
    "spotlight",
];

/// `https://soundcloud.com/<user>/<track>`, rebuilt from its two parts.
#[must_use]
pub fn track_page(input: Option<&str>) -> Option<String> {
    let text = input.filter(|i| !i.trim().is_empty())?.trim();
    let text = if text.to_ascii_lowercase().starts_with("http") {
        text.to_owned()
    } else {
        format!("https://{text}")
    };
    let uri = Url::parse(&text).ok()?;
    if uri.port().is_some() || !uri.username().is_empty() || uri.password().is_some() {
        return None;
    }
    if !matches!(uri.scheme(), "http" | "https") {
        return None;
    }
    let host = uri.host_str()?.to_lowercase();
    if !matches!(
        host.as_str(),
        "soundcloud.com" | "www.soundcloud.com" | "m.soundcloud.com"
    ) {
        return None;
    }
    let path = uri.path().to_lowercase();
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let [user, track] = parts.as_slice() else {
        return None;
    };
    if !PART.is_match(user)
        || !PART.is_match(track)
        || RESERVED_USERS.contains(user)
        || RESERVED_TRACKS.contains(track)
    {
        return None;
    }
    Some(format!("https://soundcloud.com/{user}/{track}"))
}

#[must_use]
pub fn oembed(track_page: &str) -> String {
    format!(
        "https://soundcloud.com/oembed?format=json&url={}",
        escape_data(track_page)
    )
}

/// SoundCloud's permalink style: lower case, accents folded, apostrophes dropped, the rest hyphens.
#[must_use]
pub fn slug(text: Option<&str>) -> String {
    let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
        return String::new();
    };
    let replaced = text.replace(['\'', '’'], "").replace('&', " ");
    let mut out = String::new();
    for ch in replaced.nfd() {
        if is_combining_mark(ch) {
            continue;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('-');
        }
    }
    DASHES.replace_all(&out, "-").trim_matches('-').to_owned()
}

/// At most `max` permalinks to check, best first: the uploaders, then the first artist, with the title's slug.
#[must_use]
pub fn guesses(artist: &str, title: &str, uploader: Option<&str>, max: usize) -> Vec<String> {
    let track = slug(Some(&TITLE_NOISE.replace_all(title, "")));
    if track.is_empty() || title.contains('…') || title.to_lowercase().contains("(truncated)") {
        return Vec::new();
    }
    let mut users: Vec<String> = COMMA
        .split(uploader.unwrap_or(""))
        .map(|name| slug(Some(&BRACKET_TAIL.replace(name, ""))))
        .collect();
    users.push(slug(Some(&discogs::first_artist(artist))));
    let mut seen_users = HashSet::new();
    let mut seen_pages = HashSet::new();
    users
        .into_iter()
        .filter(|u| !u.is_empty() && seen_users.insert(u.clone()))
        .filter_map(|u| track_page(Some(&format!("https://soundcloud.com/{u}/{track}"))))
        .filter(|p| seen_pages.insert(p.clone()))
        .take(max)
        .collect()
}

/// A track's oEmbed answer; a playlist or a profile is not a track.
pub fn parse_oembed(
    json: &str,
    track_page: &str,
) -> Result<Option<SoundCloudTrack>, serde_json::Error> {
    let r: Value = serde_json::from_str(json)?;
    let text = |name: &str| r.get(name).and_then(Value::as_str);
    let html = text("html").unwrap_or("");
    let lower = html.to_lowercase();
    if lower.contains("playlists") || lower.contains("users%2f") {
        return Ok(None);
    }
    let author = text("author_name").map(str::to_owned);
    // oEmbed titles read "Something Different by Codex Spiralis".
    let mut title = text("title").unwrap_or("").to_owned();
    if let Some(a) = &author {
        let suffix = format!(" by {a}");
        if title.ends_with(&suffix) {
            title.truncate(title.len() - suffix.len());
        }
    }
    let description = text("description").unwrap_or("");
    Ok(Some(SoundCloudTrack {
        url: track_page.to_owned(),
        title,
        author,
        track_id: TRACK_ID.captures(html).and_then(|m| m[1].parse().ok()),
        bandcamp_urls: bandcamp_pages(BANDCAMP_LINK.find_iter(description).map(|m| m.as_str())),
    }))
}

pub const TTL: Duration = Duration::days(7);

type Cached = (Option<SoundCloudTrack>, DateTime<Utc>);

pub struct SoundCloudSource {
    pub fetcher: PoliteFetcher,
    clock: SharedClock,
    cache: Mutex<HashMap<String, Cached>>,
}

impl SoundCloudSource {
    #[must_use]
    pub fn new(fetcher: PoliteFetcher, clock: SharedClock) -> Self {
        Self {
            fetcher,
            clock,
            cache: Mutex::default(),
        }
    }

    /// The track at a canonical page URL, or `None` when SoundCloud has no such public, embeddable track.
    pub async fn check(&self, page: &str) -> Result<Option<SoundCloudTrack>, FetchError> {
        let now = self.clock.now();
        if let Some((track, at)) = lock(&self.cache).get(page)
            && now - *at < TTL
        {
            return Ok(track.clone());
        }
        let url =
            Url::parse(&oembed(page)).map_err(|_| FetchError::Transport("not a URL".into()))?;
        let track = match self.fetcher.get_string(&url).await {
            Ok(json) => parse_oembed(&json, page).map_err(|_| FetchError::Unreadable)?,
            Err(FetchError::Failed {
                status: 401 | 403 | 404,
                ..
            }) => None,
            Err(e) => return Err(e),
        };
        let mut cache = lock(&self.cache);
        if cache.len() > 2000 {
            cache.clear();
        }
        cache.insert(page.to_owned(), (track.clone(), now));
        Ok(track)
    }

    pub async fn guess(
        &self,
        artist: &str,
        title: &str,
        uploader: Option<&str>,
    ) -> Result<Option<SoundCloudTrack>, FetchError> {
        for page in guesses(artist, title, uploader, 3) {
            if let Some(found) = self.check(&page).await? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
