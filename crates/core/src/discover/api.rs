//! The server's Discover answers as the client reads them (`DiscoverApi` and the
//! DTOs at the top of `CrateResolver.cs`): camelCase JSON. The HTTP calls stay
//! with the caller; these are the shapes and the error words.

use serde::{Deserialize, Serialize};

use crate::text::escape_data_string;
use crate::time::DateTimeOffset;

/// A failed Discover call: the HTTP status (0 when the server did not answer) and the words to show.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct DiscoverApiError {
    pub status: u16,
    pub message: String,
}

impl DiscoverApiError {
    #[must_use]
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    /// The words `DiscoverApi.GetAsync` gives a failed status.
    #[must_use]
    pub fn for_status(status: u16) -> Self {
        let message = match status {
            429 => "Today's Bandcamp request cap is spent; try again tomorrow".to_owned(),
            404 => "Bandcamp has no such page".to_owned(),
            403 => "This account is not allowed to use Discover".to_owned(),
            401 => "Signed out".to_owned(),
            400 => "Not a Bandcamp label, artist or release URL".to_owned(),
            other => format!("Bandcamp lookup failed (HTTP {other})"),
        };
        Self { status, message }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseRef {
    pub url: String,
    pub r#type: String,
    pub id: Option<i64>,
    pub title: String,
    pub artist: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleasesResponse {
    pub source: String,
    pub page: String,
    pub releases: Vec<ReleaseRef>,
}

/// `DiscoverApi.Track`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiTrack {
    pub track_id: i64,
    pub number: Option<i32>,
    pub title: String,
    pub artist: String,
    pub duration: f64,
    pub track_url: Option<String>,
    pub isrc: Option<String>,
    pub playable: bool,
}

/// `DiscoverApi.Release`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    pub source: String,
    pub url: String,
    pub r#type: String,
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub label: Option<String>,
    pub label_url: Option<String>,
    pub release_date: Option<DateTimeOffset>,
    pub tags: Vec<String>,
    pub tracks: Vec<ApiTrack>,
    pub album_url: Option<String>,
    pub streaming_limit: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceUsage {
    pub used_today: i32,
    pub daily_cap: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusResponse {
    pub bandcamp: SourceUsage,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscogsCandidate {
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscogsMatch {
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscogsLookup {
    pub artist: String,
    pub title: String,
    pub candidates: Vec<DiscogsCandidate>,
    pub ambiguous: bool,
    pub best: Option<DiscogsMatch>,
}

/// A SoundCloud track found by oEmbed. `bandcamp_urls` are Bandcamp pages in its
/// description: the uploader's own buy link.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SoundCloudTrack {
    pub url: String,
    pub title: String,
    pub author: Option<String>,
    pub track_id: Option<i64>,
    #[serde(default)]
    pub bandcamp_urls: Option<Vec<String>>,
}

/// The player's media URL for one Bandcamp track: the server answers with a redirect to the stream.
#[must_use]
pub fn audio_url(track_id: i64, release_url: &str) -> String {
    format!(
        "/api/proxy/discover/bandcamp/{track_id}?release={}",
        escape_data_string(release_url)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_and_urls() {
        assert_eq!(
            DiscoverApiError::for_status(429).message,
            "Today's Bandcamp request cap is spent; try again tomorrow"
        );
        assert_eq!(
            DiscoverApiError::for_status(500).to_string(),
            "Bandcamp lookup failed (HTTP 500)"
        );
        assert_eq!(
            audio_url(7, "https://a.bandcamp.com/album/b"),
            "/api/proxy/discover/bandcamp/7?release=https%3A%2F%2Fa.bandcamp.com%2Falbum%2Fb"
        );
    }

    #[test]
    fn reads_the_server_json() {
        let json = r#"{"source":"bandcamp","url":"https://a.bandcamp.com/album/b","type":"album","id":1,"title":"B","artist":"A",
            "label":null,"labelUrl":null,"releaseDate":"2025-10-31T00:00:00+00:00","tags":[],"tracks":[{"trackId":5,"number":1,
            "title":"T","artist":"A","duration":420,"trackUrl":null,"isrc":null,"playable":true}],"albumUrl":null,"streamingLimit":3}"#;
        let r: Release = serde_json::from_str(json).unwrap();
        assert_eq!(r.tracks[0].track_id, 5);
        assert_eq!(
            r.release_date.map(|d| d.date().to_string()).as_deref(),
            Some("2025-10-31")
        );
    }
}
