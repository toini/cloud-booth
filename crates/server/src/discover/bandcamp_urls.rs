//! The only Bandcamp URLs the server will fetch (`BandcampUrls.cs`, ADR 20261025-54 §9). Input is
//! parsed into one of these shapes and the URL rebuilt from the parts: no other host, no `/search`,
//! no `/api/`, no query string.

use std::sync::LazyLock;

use regex::Regex;
use url::Url;

use crate::re;

static SUBDOMAIN: LazyLock<Regex> = LazyLock::new(|| re("^[a-z0-9][a-z0-9-]{0,62}$"));
static RELEASE_PATH: LazyLock<Regex> =
    LazyLock::new(|| re("^/(?P<kind>album|track)/(?P<slug>[a-z0-9][a-z0-9-]{0,200})/?$"));

/// bandcamp.com's own pages, and subdomains that are not artist or label pages.
const RESERVED: [&str; 9] = [
    "www", "bandcamp", "daily", "blog", "get", "f4", "t4", "s4", "api",
];

/// A label's or artist's `/music` page, from any URL on that subdomain (or the bare subdomain).
#[must_use]
pub fn music_page(input: Option<&str>) -> Option<String> {
    host_of(input?).map(|host| format!("https://{host}/music"))
}

/// A release or track page, canonical.
#[must_use]
pub fn release_page(input: Option<&str>) -> Option<String> {
    let uri = try_parse(input?)?;
    let host = host_of(uri.host_str()?)?;
    let path = uri.path().to_lowercase();
    let m = RELEASE_PATH.captures(&path)?;
    Some(format!("https://{host}/{}/{}", &m["kind"], &m["slug"]))
}

/// The stream CDN. A redirect goes nowhere else.
#[must_use]
pub fn is_stream_url(url: Option<&str>) -> bool {
    url.and_then(|u| Url::parse(u).ok()).is_some_and(|u| {
        u.scheme() == "https"
            && u.host_str()
                .is_some_and(|h| h.to_ascii_lowercase().ends_with(".bcbits.com"))
    })
}

fn host_of(input: &str) -> Option<String> {
    let text = input.trim();
    if text.is_empty() {
        return None;
    }
    let host = if let Some(uri) = try_parse(text) {
        uri.host_str()?.to_owned()
    } else if !text.contains('/') && !text.contains(':') {
        if text.contains('.') {
            text.to_owned()
        } else {
            format!("{text}.bandcamp.com")
        }
    } else {
        return None;
    };
    let host = host.to_lowercase();
    let sub = host.strip_suffix(".bandcamp.com")?;
    if !SUBDOMAIN.is_match(sub) || RESERVED.contains(&sub) {
        return None;
    }
    Some(host)
}

fn try_parse(input: &str) -> Option<Url> {
    let text = input.trim();
    if text.is_empty() {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    let text = if lower.starts_with("http://") || lower.starts_with("https://") {
        text.to_owned()
    } else if text.contains('/') {
        format!("https://{text}")
    } else {
        return None;
    };
    let parsed = Url::parse(&text).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.port().is_some() {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    Some(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn music_pages() {
        for (input, expected) in [
            (
                "https://carnivorrecords.bandcamp.com",
                "https://carnivorrecords.bandcamp.com/music",
            ),
            (
                "http://carnivorrecords.bandcamp.com/",
                "https://carnivorrecords.bandcamp.com/music",
            ),
            (
                "https://CarnivorRecords.bandcamp.com/album/internal-motion?x=1",
                "https://carnivorrecords.bandcamp.com/music",
            ),
            (
                "carnivorrecords.bandcamp.com/music",
                "https://carnivorrecords.bandcamp.com/music",
            ),
            (
                "carnivorrecords",
                "https://carnivorrecords.bandcamp.com/music",
            ),
        ] {
            assert_eq!(
                music_page(Some(input)).as_deref(),
                Some(expected),
                "{input}"
            );
        }
    }

    #[test]
    fn not_music_pages() {
        for input in [
            Some("https://bandcamp.com/search?q=x"),
            Some("https://bandcamp.com/toini"),
            Some("https://www.bandcamp.com/"),
            Some("https://evil.example.com/x.bandcamp.com"),
            Some("https://x.bandcamp.com.evil.example/"),
            Some("https://x.bandcamp.com:8443/"),
            Some("https://user@x.bandcamp.com/"),
            Some("ftp://x.bandcamp.com/"),
            Some("https://t4.bandcamp.com/"),
            Some(""),
            None,
        ] {
            assert_eq!(music_page(input), None, "{input:?}");
        }
    }

    #[test]
    fn release_pages() {
        assert_eq!(
            release_page(Some(
                "https://darkersounds.bandcamp.com/album/shadow-alliance-ep"
            ))
            .as_deref(),
            Some("https://darkersounds.bandcamp.com/album/shadow-alliance-ep")
        );
        assert_eq!(
            release_page(Some(
                "darkersounds.bandcamp.com/track/joint-listening-post/?from=x#t"
            ))
            .as_deref(),
            Some("https://darkersounds.bandcamp.com/track/joint-listening-post")
        );
        for input in [
            "https://darkersounds.bandcamp.com/music",
            "https://darkersounds.bandcamp.com/api/x/album/y",
            "https://darkersounds.bandcamp.com/album/../api",
            "https://bandcamp.com/album/x",
            "https://example.com/album/x",
        ] {
            assert_eq!(release_page(Some(input)), None, "{input}");
        }
    }

    #[test]
    fn stream_urls() {
        assert!(is_stream_url(Some(
            "https://t4.bcbits.com/stream/abc/mp3-128/1?p=0"
        )));
        assert!(!is_stream_url(Some("http://t4.bcbits.com/stream/abc")));
        assert!(!is_stream_url(Some(
            "https://bcbits.com.evil.example/stream"
        )));
        assert!(!is_stream_url(Some("https://example.com/")));
    }
}
