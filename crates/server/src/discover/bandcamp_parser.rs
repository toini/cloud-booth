//! Reads Bandcamp's HTML (`BandcampParser.cs`, ADR 20261025-54 §1.2). Pure functions over a page's
//! text, tested against recorded pages. A page this cannot read gives an empty list or `None`.

use std::collections::HashSet;
use std::sync::LazyLock;

use chrono::{DateTime, NaiveDateTime, Utc};
use regex::Regex;
use serde_json::Value;
use url::Url;

use crate::re;

/// A release as listed on a `/music` page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseRef {
    pub url: String,
    pub kind: String,
    pub id: Option<i64>,
    pub title: String,
    pub artist: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub track_id: i64,
    pub number: Option<i32>,
    pub title: String,
    pub artist: String,
    pub duration: f64,
    pub track_url: Option<String>,
    pub stream_url: Option<String>,
    pub stream_expires: Option<DateTime<Utc>>,
    pub isrc: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub url: String,
    pub kind: String,
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub label: Option<String>,
    pub label_url: Option<String>,
    pub release_date: Option<DateTime<Utc>>,
    pub tags: Vec<String>,
    pub tracks: Vec<Track>,
    pub album_url: Option<String>,
    pub streaming_limit: Option<i32>,
}

static GRID_ITEM: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r#"<li\s+data-item-id="(?P<type>album|track)-(?P<id>\d+)"[^>]*>\s*<a\s+href="(?P<href>[^"]+)"[\s\S]*?<p class="title">(?P<title>[\s\S]*?)</p>"#,
    )
});
static ARTIST_OVERRIDE: LazyLock<Regex> =
    LazyLock::new(|| re(r#"<span class="artist-override">(?P<artist>[\s\S]*?)</span>"#));
static CLIENT_ITEMS: LazyLock<Regex> =
    LazyLock::new(|| re(r#"data-client-items="(?P<json>[^"]*)""#));
static TRALBUM: LazyLock<Regex> = LazyLock::new(|| re(r#"data-tralbum="(?P<json>[^"]*)""#));
static BAND: LazyLock<Regex> = LazyLock::new(|| re(r#"data-band="(?P<json>[^"]*)""#));
static LD_JSON: LazyLock<Regex> =
    LazyLock::new(|| re(r#"<script type="application/ld\+json">(?P<json>[\s\S]*?)</script>"#));
static TAGS: LazyLock<Regex> = LazyLock::new(|| re(r"<[^>]+>"));
static SPACES: LazyLock<Regex> = LazyLock::new(|| re(r"\s+"));
/// "01. obwigszyh - 1616 (Original Mix)": labels often put the number and artist into the title.
static NUMBER_PREFIX: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*\d{1,3}\s*[.)\-]\s*"));
static STREAM_TOKEN: LazyLock<Regex> = LazyLock::new(|| re(r"[?&]token=(\d{9,11})_"));

/// The releases on a `/music` page, in page order.
#[must_use]
pub fn parse_music_page(html: &str, page_url: &Url) -> Vec<ReleaseRef> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();

    for m in GRID_ITEM.captures_iter(html) {
        let Some(url) = absolute(page_url, Some(&html_decode(&m["href"]))) else {
            continue;
        };
        if !seen.insert(url.to_lowercase()) {
            continue;
        }
        let mut title_html = m["title"].to_owned();
        let mut artist = None;
        if let Some(over) = ARTIST_OVERRIDE.captures(&title_html) {
            artist = Some(clean(&over["artist"]));
            let start = over.get(0).map_or(0, |g| g.start());
            title_html.truncate(start);
        }
        let title = clean(&TAGS.replace_all(&title_html, " "));
        result.push(ReleaseRef {
            url,
            kind: m["type"].to_owned(),
            id: m["id"].parse().ok(),
            title,
            artist,
        });
    }

    // Everything after the first rows is lazy-loaded from this attribute.
    if let Some(client) = CLIENT_ITEMS.captures(html) {
        // A changed attribute format loses the older releases, not the page.
        if let Ok(Value::Array(items)) =
            serde_json::from_str::<Value>(&html_decode(&client["json"]))
        {
            for item in &items {
                let Some(url) = absolute(page_url, str_of(item, "page_url").as_deref()) else {
                    continue;
                };
                if !seen.insert(url.to_lowercase()) {
                    continue;
                }
                let kind = str_of(item, "type").unwrap_or_else(|| {
                    if url.contains("/track/") {
                        "track".into()
                    } else {
                        "album".into()
                    }
                });
                result.push(ReleaseRef {
                    kind,
                    id: long_of(item, "id"),
                    title: str_of(item, "title").unwrap_or_default(),
                    artist: str_of(item, "artist"),
                    url,
                });
            }
        }
    }
    result
}

/// A release or track page, or `None` when the page carries no release data.
#[must_use]
pub fn parse_release(html: &str, page_url: &Url) -> Option<Release> {
    let tralbum = TRALBUM.captures(html)?;
    let root: Value = serde_json::from_str(&html_decode(&tralbum["json"])).ok()?;
    let current = root.get("current").filter(|c| c.is_object());

    let kind = str_of(&root, "item_type").unwrap_or_else(|| {
        if page_url.path().starts_with("/track/") {
            "track".into()
        } else {
            "album".into()
        }
    });
    let release_artist = clean(&str_of(&root, "artist").unwrap_or_default());
    let title = clean(&current.and_then(|c| str_of(c, "title")).unwrap_or_default());
    let id = long_of(&root, "id").unwrap_or(0);

    // A track page reports its album's date; an album page has both.
    let date = parse_date(str_of(&root, "album_release_date").as_deref()).or_else(|| {
        current.and_then(|c| {
            parse_date(str_of(c, "release_date").as_deref())
                .or_else(|| parse_date(str_of(c, "publish_date").as_deref()))
        })
    });

    let album_url = absolute(page_url, str_of(&root, "album_url").as_deref());
    let limit = root
        .get("play_cap_data")
        .filter(|c| c.is_object())
        .and_then(|c| long_of(c, "streaming_limit"))
        .and_then(|l| i32::try_from(l).ok());
    let isrc = current.and_then(|c| str_of(c, "isrc"));
    let page_left = left_part(page_url);

    let mut tracks = Vec::new();
    if let Some(Value::Array(infos)) = root.get("trackinfo") {
        for t in infos {
            let Some(track_id) = long_of(t, "track_id").or_else(|| long_of(t, "id")) else {
                continue;
            };
            let (track_title, track_artist) = split_title(
                &str_of(t, "title").unwrap_or_default(),
                str_of(t, "artist").as_deref(),
                &release_artist,
            );
            let stream = t
                .get("file")
                .filter(|f| f.is_object())
                .and_then(|f| str_of(f, "mp3-128"));
            let track_url = absolute(page_url, str_of(t, "title_link").as_deref())
                .or_else(|| (kind == "track").then(|| page_left.clone()));
            tracks.push(Track {
                track_id,
                number: long_of(t, "track_num").and_then(|n| i32::try_from(n).ok()),
                title: track_title,
                artist: track_artist,
                duration: t.get("duration").and_then(Value::as_f64).unwrap_or(0.0),
                track_url,
                stream_expires: stream_expiry(stream.as_deref()),
                stream_url: stream,
                isrc: if kind == "track" { isrc.clone() } else { None },
            });
        }
    }

    let (label, label_url) = read_label(html);
    Some(Release {
        url: page_left,
        album_url: if kind == "track" { album_url } else { None },
        kind,
        id,
        title,
        artist: release_artist,
        label,
        label_url,
        release_date: date,
        tags: read_keywords(html),
        tracks,
        streaming_limit: limit,
    })
}

/// Stream URLs end in `token=<unix expiry>_<signature>`; the expiry is fetch time + 24 h.
#[must_use]
pub fn stream_expiry(stream_url: Option<&str>) -> Option<DateTime<Utc>> {
    let m = STREAM_TOKEN.captures(stream_url?)?;
    DateTime::from_timestamp(m[1].parse().ok()?, 0)
}

#[must_use]
pub fn split_title(
    raw_title: &str,
    track_artist: Option<&str>,
    release_artist: &str,
) -> (String, String) {
    let title = clean(raw_title);
    let artist = clean(track_artist.unwrap_or(""));
    if !artist.is_empty() {
        return (title, artist);
    }
    // Only strip a leading number when an "artist - title" follows, so a track called "1616" keeps its name.
    let without_number = NUMBER_PREFIX.replace(&title, "");
    if let Some(dash) = without_number.find(" - ").filter(|d| *d > 0) {
        return (
            without_number[dash + 3..].trim().to_owned(),
            without_number[..dash].trim().to_owned(),
        );
    }
    (title, release_artist.to_owned())
}

fn read_label(html: &str) -> (Option<String>, Option<String>) {
    let mut name = None;
    let mut url = None;
    if let Some(ld) = LD_JSON.captures(html)
        && let Ok(doc) = serde_json::from_str::<Value>(&ld["json"])
        && let Some(publisher) = doc.get("publisher").filter(|p| p.is_object())
    {
        name = str_of(publisher, "name");
        url = str_of(publisher, "@id");
    }
    if name.is_none()
        && let Some(band) = BAND.captures(html)
        && let Ok(doc) = serde_json::from_str::<Value>(&html_decode(&band["json"]))
    {
        name = str_of(&doc, "name");
    }
    (name.map(|n| clean(&n)), url)
}

fn read_keywords(html: &str) -> Vec<String> {
    let Some(ld) = LD_JSON.captures(html) else {
        return Vec::new();
    };
    let Ok(doc) = serde_json::from_str::<Value>(&ld["json"]) else {
        return Vec::new();
    };
    let values: Vec<String> = match doc.get("keywords") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().unwrap_or("").to_owned())
            .collect(),
        Some(Value::String(s)) => s.split(',').map(str::to_owned).collect(),
        _ => Vec::new(),
    };
    let mut seen = HashSet::new();
    values
        .into_iter()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty() && seen.insert(v.to_lowercase()))
        .collect()
}

fn parse_date(value: Option<&str>) -> Option<DateTime<Utc>> {
    NaiveDateTime::parse_from_str(value?, "%d %b %Y %H:%M:%S GMT")
        .ok()
        .map(|d| d.and_utc())
}

/// `new UriBuilder(abs) { Scheme = https, Port = -1, Query = "", Fragment = "" }`.
pub(crate) fn absolute(page: &Url, href: Option<&str>) -> Option<String> {
    let href = href.filter(|h| !h.trim().is_empty())?;
    let mut abs = page.join(href).ok()?;
    if !matches!(abs.scheme(), "http" | "https") {
        return None;
    }
    abs.set_scheme("https").ok()?;
    abs.set_port(None).ok()?;
    abs.set_query(None);
    abs.set_fragment(None);
    Some(abs.to_string())
}

/// `GetLeftPart(UriPartial.Path)`.
fn left_part(url: &Url) -> String {
    let mut u = url.clone();
    u.set_query(None);
    u.set_fragment(None);
    u.to_string()
}

pub(crate) fn html_decode(s: &str) -> String {
    html_escape::decode_html_entities(s).into_owned()
}

fn clean(s: &str) -> String {
    SPACES.replace_all(&html_decode(s), " ").trim().to_owned()
}

/// A string as-is, a number as its JSON text, anything else nothing.
pub(crate) fn str_of(e: &Value, name: &str) -> Option<String> {
    match e.as_object()?.get(name)? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub(crate) fn long_of(e: &Value, name: &str) -> Option<i64> {
    match e.as_object()?.get(name)? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}
