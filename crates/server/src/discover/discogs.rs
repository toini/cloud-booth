//! Discogs (`DiscogsParser.cs`, `DiscogsRanking.cs`, `DiscogsSource.cs`, ADR 20261025-54 "Crates"):
//! pure parsing of the API's JSON, the name keys for matching, the ranking, and the cached source.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, PoisonError};

use chrono::{DateTime, Duration, Utc};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;
use url::Url;

use super::bandcamp_urls;
use super::fetcher::{FetchError, PoliteFetcher};
use crate::clock::SharedClock;
use crate::re;

/// One row of a Discogs database search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    pub id: i64,
    pub artist: String,
    pub title: String,
    pub year: Option<String>,
    pub labels: Vec<String>,
    pub catno: Option<String>,
    pub formats: Vec<String>,
    pub uri: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credit {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscogsTrack {
    pub position: Option<String>,
    pub title: String,
    pub artists: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscogsRelease {
    pub id: i64,
    pub title: String,
    pub artists: Vec<Credit>,
    pub labels: Vec<Credit>,
    pub released: Option<String>,
    pub year: Option<String>,
    pub uri: Option<String>,
    pub tracklist: Vec<DiscogsTrack>,
    pub note_urls: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub id: i64,
    pub name: String,
    pub urls: Vec<String>,
}

pub(crate) static BANDCAMP_LINK: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?i)https?://[a-z0-9-]+\.bandcamp\.com[^\s"'<>\]\)]*"#));

fn str_of(e: &Value, name: &str) -> Option<String> {
    match e.get(name)? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn strings(e: &Value, name: &str) -> Vec<String> {
    match e.get(name) {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

fn credits(e: &Value, name: &str) -> Vec<Credit> {
    let Some(Value::Array(a)) = e.get(name) else {
        return Vec::new();
    };
    a.iter()
        .filter_map(|c| {
            let id = c.get("id").and_then(Value::as_i64).unwrap_or(0);
            str_of(c, "name")
                .filter(|n| !n.is_empty())
                .map(|name| Credit { id, name })
        })
        .collect()
}

fn distinct(items: impl IntoIterator<Item = String>, ignore_case: bool) -> Vec<String> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|s| {
            seen.insert(if ignore_case {
                s.to_lowercase()
            } else {
                s.clone()
            })
        })
        .collect()
}

pub fn parse_search(json: &str) -> Result<Vec<SearchResult>, serde_json::Error> {
    let doc: Value = serde_json::from_str(json)?;
    let Some(Value::Array(results)) = doc.get("results") else {
        return Ok(Vec::new());
    };
    Ok(results
        .iter()
        .filter(|r| str_of(r, "type").is_none_or(|t| t == "release"))
        .filter_map(|r| {
            let id = r.get("id")?.as_i64()?;
            // "Artist - Release": the search's only artist field.
            let full = str_of(r, "title").unwrap_or_default();
            let (artist, title) = match full.find(" - ").filter(|d| *d > 0) {
                Some(dash) => (&full[..dash], &full[dash + 3..]),
                None => ("", full.as_str()),
            };
            Some(SearchResult {
                id,
                artist: artist.trim().to_owned(),
                title: title.trim().to_owned(),
                year: str_of(r, "year"),
                labels: strings(r, "label"),
                catno: str_of(r, "catno"),
                formats: strings(r, "format"),
                uri: str_of(r, "uri"),
            })
        })
        .collect())
}

pub fn parse_release(json: &str) -> Result<Option<DiscogsRelease>, serde_json::Error> {
    let r: Value = serde_json::from_str(json)?;
    let Some(id) = r.get("id").and_then(Value::as_i64) else {
        return Ok(None);
    };
    let tracklist = match r.get("tracklist") {
        Some(Value::Array(tl)) => tl
            .iter()
            .filter(|t| str_of(t, "type_").is_none_or(|k| k == "track"))
            .map(|t| DiscogsTrack {
                position: str_of(t, "position"),
                title: str_of(t, "title").unwrap_or_default(),
                artists: credits(t, "artists").into_iter().map(|c| c.name).collect(),
            })
            .collect(),
        _ => Vec::new(),
    };
    let notes = str_of(&r, "notes").unwrap_or_default();
    let year = match r.get("year") {
        Some(Value::Number(n)) => n.as_i64().map(|y| y.to_string()),
        _ => str_of(&r, "year"),
    };
    Ok(Some(DiscogsRelease {
        id,
        title: str_of(&r, "title").unwrap_or_default(),
        artists: credits(&r, "artists"),
        labels: credits(&r, "labels"),
        released: str_of(&r, "released"),
        year,
        uri: str_of(&r, "uri"),
        tracklist,
        note_urls: distinct(
            BANDCAMP_LINK
                .find_iter(&notes)
                .map(|m| m.as_str().to_owned()),
            false,
        ),
    }))
}

pub fn parse_profile(json: &str) -> Result<Option<Profile>, serde_json::Error> {
    let r: Value = serde_json::from_str(json)?;
    let Some(id) = r.get("id").and_then(Value::as_i64) else {
        return Ok(None);
    };
    Ok(Some(Profile {
        id,
        name: str_of(&r, "name").unwrap_or_default(),
        urls: strings(&r, "urls"),
    }))
}

/// The Bandcamp label or artist pages among some links, as canonical pages.
pub fn bandcamp_pages<'a>(urls: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    distinct(
        urls.into_iter().filter_map(|u| {
            bandcamp_urls::release_page(Some(u)).or_else(|| bandcamp_urls::music_page(Some(u)))
        }),
        true,
    )
}

/// Name keys for matching (`DiscogsNames`): lower case, accents folded, Discogs' "(2)" and "*" dropped.
pub mod names {
    use super::*;

    static DISAMBIGUATION: LazyLock<Regex> = LazyLock::new(|| re(r"\s\(\d+\)$"));
    static SEPARATORS: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?i)\s*(?:,|&|\band\b|\bfeat\.?\s|\bft\.?\s|\bfeaturing\s|\bvs\.?\s|\sx\s)\s*")
    });
    static TITLE_NOISE: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?i)[\(\[]\s*original\s+mix\s*[\)\]]"));
    static TRUNCATED_MARK: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?i)\(\s*truncated\s*\)|\btruncated\)?$"));

    #[must_use]
    pub fn is_truncated(title: Option<&str>) -> bool {
        title.is_some_and(|t| t.contains('…') || t.to_lowercase().contains("truncated"))
    }

    /// A title as transcribed from a screenshot, made searchable.
    #[must_use]
    pub fn clean_title(title: Option<&str>) -> String {
        let Some(original) = title.filter(|t| !t.trim().is_empty()) else {
            return String::new();
        };
        let mut t = original;
        if let Some(cut) = t.find('…') {
            t = &t[..cut];
        }
        let mut t = TRUNCATED_MARK.replace_all(t, " ").trim().to_owned();
        if let Some(open) = t.rfind('(')
            && !t[open..].contains(')')
            && is_truncated(Some(original))
        {
            t = t[..open].trim().to_owned();
        }
        t
    }

    #[must_use]
    pub fn normalize(s: Option<&str>) -> String {
        let Some(s) = s.filter(|s| !s.trim().is_empty()) else {
            return String::new();
        };
        let mut out = String::with_capacity(s.len());
        for ch in s.nfd() {
            if is_combining_mark(ch) {
                continue;
            }
            if ch.is_alphanumeric() {
                out.extend(ch.to_lowercase());
            } else {
                out.push(' ');
            }
        }
        out.split(' ')
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// "Tengri (3) & Jahbo*" → {"tengri", "jahbo"}.
    #[must_use]
    pub fn artist_keys(credit: Option<&str>) -> HashSet<String> {
        SEPARATORS
            .split(credit.unwrap_or(""))
            .map(|a| {
                normalize(Some(
                    &DISAMBIGUATION.replace(a.trim().trim_end_matches('*'), ""),
                ))
            })
            .filter(|a| !a.is_empty())
            .collect()
    }

    /// The same, keeping Discogs' "(2)": two artists who share a name are two identities.
    #[must_use]
    pub fn identities(credit: Option<&str>) -> HashSet<String> {
        SEPARATORS
            .split(credit.unwrap_or(""))
            .map(|a| a.trim().trim_end_matches('*').to_lowercase())
            .filter(|a| !a.is_empty())
            .collect()
    }

    #[must_use]
    pub fn is_various(credit: Option<&str>) -> bool {
        matches!(
            normalize(credit).as_str(),
            "various" | "various artists" | "va"
        )
    }

    /// What to send as Discogs' `track` parameter: the clean title, punctuation kept.
    #[must_use]
    pub fn search_title(title: Option<&str>) -> String {
        TITLE_NOISE
            .replace_all(&clean_title(title), " ")
            .split(' ')
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[must_use]
    pub fn title_key(title: Option<&str>) -> String {
        normalize(Some(&TITLE_NOISE.replace_all(&clean_title(title), " ")))
    }

    /// Equal, or (for a title cut off in the screenshot) one starting with the other.
    #[must_use]
    pub fn title_matches(wanted: Option<&str>, candidate: Option<&str>, truncated: bool) -> bool {
        let a = title_key(wanted);
        let b = title_key(candidate);
        if a.is_empty() || b.is_empty() {
            return false;
        }
        a == b || (truncated && a.chars().count() >= 3 && b.starts_with(&a))
    }
}

pub const WEB: &str = "https://www.discogs.com";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub id: i64,
    pub artist: String,
    pub title: String,
    pub year: Option<String>,
    pub labels: Vec<String>,
    pub catno: Option<String>,
    pub formats: Vec<String>,
    pub web_url: Option<String>,
    pub score: i32,
}

/// Score: every artist credited 4, some 3, a compilation 2, none dropped; a single named after the
/// track +1; a digital ("File") release +1. Ties go to the newer release, then the lower id.
#[must_use]
pub fn rank(results: &[SearchResult], artist: &str, title: &str) -> Vec<Candidate> {
    let wanted = names::artist_keys(Some(artist));
    let mut list: Vec<Candidate> = results
        .iter()
        .filter_map(|r| {
            let credited = names::artist_keys(Some(&r.artist));
            let mut score = if !wanted.is_empty() && wanted.is_subset(&credited) {
                4
            } else if !wanted.is_disjoint(&credited) {
                3
            } else if names::is_various(Some(&r.artist)) {
                2
            } else {
                return None;
            };
            if names::title_matches(Some(title), Some(&r.title), false) {
                score += 1;
            }
            if r.formats.iter().any(|f| f.eq_ignore_ascii_case("File")) {
                score += 1;
            }
            let web_url = r.uri.as_ref().map(|u| {
                if u.starts_with("http") {
                    u.clone()
                } else {
                    format!("{WEB}{u}")
                }
            });
            Some(Candidate {
                id: r.id,
                artist: r.artist.clone(),
                title: r.title.clone(),
                year: r.year.clone(),
                labels: r.labels.clone(),
                catno: r.catno.clone(),
                formats: r.formats.clone(),
                web_url,
                score,
            })
        })
        .collect();
    let year = |c: &Candidate| {
        c.year
            .as_deref()
            .and_then(|y| y.trim().parse::<i32>().ok())
            .unwrap_or(0)
    };
    list.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then(year(b).cmp(&year(a)))
            .then(a.id.cmp(&b.id))
    });
    list
}

/// Ambiguous when the two best share a score but are credited to different identities.
#[must_use]
pub fn is_ambiguous(ranked: &[Candidate]) -> bool {
    let [a, b, ..] = ranked else { return false };
    if a.score != b.score
        || names::is_various(Some(&a.artist))
        || names::is_various(Some(&b.artist))
    {
        return false;
    }
    names::artist_keys(Some(&a.artist)) == names::artist_keys(Some(&b.artist))
        && names::identities(Some(&a.artist)) != names::identities(Some(&b.artist))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Lookup {
    pub artist: String,
    pub title: String,
    pub candidates: Vec<Candidate>,
    pub ambiguous: bool,
    pub best: Option<Match>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Match {
    pub id: i64,
    pub title: String,
    pub artists: String,
    pub labels: Vec<String>,
    pub released: Option<String>,
    pub web_url: Option<String>,
    pub track_found: bool,
    pub track_title: Option<String>,
    pub bandcamp_urls: Vec<String>,
}

pub const API: &str = "https://api.discogs.com";
pub const TTL: Duration = Duration::days(7);
const MAX_CACHED: usize = 4000;

static PARENS: LazyLock<Regex> = LazyLock::new(|| re(r"\([^)]*\)"));
static FIRST_ARTIST_SPLIT: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\s*(?:,|&|\bfeat\.?\s|\bft\.?\s|\bvs\.?\s)\s*"));

/// `Uri.EscapeDataString`: everything but the unreserved characters.
pub(crate) fn escape_data(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, crate::URI_DATA).to_string()
}

#[must_use]
pub fn search_url(artist: &str, title: &str) -> String {
    format!(
        "{API}/database/search?type=release&artist={}&track={}&per_page=10",
        escape_data(artist),
        escape_data(title)
    )
}

#[must_use]
pub fn release_url(id: i64) -> String {
    format!("{API}/releases/{id}")
}

#[must_use]
pub fn label_url(id: i64) -> String {
    format!("{API}/labels/{id}")
}

#[must_use]
pub fn artist_url(id: i64) -> String {
    format!("{API}/artists/{id}")
}

/// "The Hierophants (Via Axis, Purist & Yachay)" → "The Hierophants"; "Raveen ft. Mafia" → "Raveen".
#[must_use]
pub fn first_artist(artist: &str) -> String {
    let plain = PARENS.replace_all(artist, " ");
    FIRST_ARTIST_SPLIT
        .split(&plain)
        .next()
        .unwrap_or("")
        .trim()
        .to_owned()
}

pub struct DiscogsSource {
    pub fetcher: PoliteFetcher,
    clock: SharedClock,
    cache: Mutex<HashMap<String, (String, DateTime<Utc>)>>,
}

impl DiscogsSource {
    #[must_use]
    pub fn new(fetcher: PoliteFetcher, clock: SharedClock) -> Self {
        Self {
            fetcher,
            clock,
            cache: Mutex::default(),
        }
    }

    /// Searches by the first artist and the title, ranks, and unless that is ambiguous (or
    /// `release_id` names Toni's pick) reads the best release and its labels' and artists' links.
    pub async fn lookup(
        &self,
        artist: &str,
        title: &str,
        release_id: Option<i64>,
    ) -> Result<Lookup, FetchError> {
        let first = first_artist(artist);
        let query = names::search_title(Some(title));
        let ranked = if query.is_empty() || first.is_empty() {
            Vec::new()
        } else {
            let json = self.get(&search_url(&first, &query)).await?;
            rank(
                &parse_search(&json).map_err(|_| FetchError::Unreadable)?,
                artist,
                title,
            )
        };
        let ambiguous = release_id.is_none() && is_ambiguous(&ranked);
        let pick = release_id.or_else(|| {
            if ambiguous {
                None
            } else {
                ranked.first().map(|c| c.id)
            }
        });
        let best = match pick {
            Some(id) => self.matched(id, artist, title).await?,
            None => None,
        };
        Ok(Lookup {
            artist: artist.to_owned(),
            title: title.to_owned(),
            candidates: ranked.into_iter().take(6).collect(),
            ambiguous,
            best,
        })
    }

    async fn matched(
        &self,
        id: i64,
        artist: &str,
        title: &str,
    ) -> Result<Option<Match>, FetchError> {
        let json = self.get(&release_url(id)).await?;
        let Some(release) = parse_release(&json).map_err(|_| FetchError::Unreadable)? else {
            return Ok(None);
        };
        let truncated = names::is_truncated(Some(title));
        let track = release
            .tracklist
            .iter()
            .find(|t| names::title_matches(Some(title), Some(&t.title), truncated));

        let mut urls = bandcamp_pages(release.note_urls.iter().map(String::as_str));
        let mut label_ids = Vec::new();
        for label in release.labels.iter().filter(|l| l.id > 0) {
            if !label_ids.contains(&label.id) {
                label_ids.push(label.id);
            }
        }
        for id in label_ids.into_iter().take(2) {
            if let Some(p) = self.profile(&label_url(id)).await? {
                urls.extend(bandcamp_pages(p.urls.iter().map(String::as_str)));
            }
        }
        // The item's own artists, as credited on the release.
        let wanted = names::artist_keys(Some(artist));
        if urls.is_empty()
            && let Some(credit) = release
                .artists
                .iter()
                .find(|a| a.id > 0 && !names::artist_keys(Some(&a.name)).is_disjoint(&wanted))
            && let Some(p) = self.profile(&artist_url(credit.id)).await?
        {
            urls.extend(bandcamp_pages(p.urls.iter().map(String::as_str)));
        }

        Ok(Some(Match {
            id: release.id,
            title: release.title.clone(),
            artists: release
                .artists
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            labels: distinct(release.labels.iter().map(|l| l.name.clone()), false),
            released: release.released.clone().or_else(|| release.year.clone()),
            web_url: release.uri.clone(),
            track_found: track.is_some(),
            track_title: track.map(|t| t.title.clone()),
            bandcamp_urls: distinct(urls, true),
        }))
    }

    async fn profile(&self, url: &str) -> Result<Option<Profile>, FetchError> {
        match self.get(url).await {
            Ok(json) => parse_profile(&json).map_err(|_| FetchError::Unreadable),
            Err(FetchError::Failed { status: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn get(&self, url: &str) -> Result<String, FetchError> {
        let now = self.clock.now();
        if let Some((json, at)) = lock(&self.cache).get(url)
            && now - *at < TTL
        {
            return Ok(json.clone());
        }
        let parsed = Url::parse(url).map_err(|_| FetchError::Transport("not a URL".into()))?;
        let json = self.fetcher.get_string(&parsed).await?;
        let mut cache = lock(&self.cache);
        if cache.len() >= MAX_CACHED {
            let drop: Vec<String> = cache.keys().take(MAX_CACHED / 4).cloned().collect();
            for k in drop {
                cache.remove(&k);
            }
        }
        cache.insert(url.to_owned(), (json.clone(), now));
        Ok(json)
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
