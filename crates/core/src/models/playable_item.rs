//! `PlayableSource` and `PlayableItem` (ADR 20261025-54 §2.3): a discovery
//! preview is a [`FileEntry`] with an external source.

use super::file_entry::FileEntry;
use crate::nml::Track;

/// Where a discovery preview's audio comes from. `stream_url` is our own
/// endpoint, which answers with a redirect to the store's CDN, so the bytes
/// never pass through Cloud Run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayableSource {
    pub source: String,
    pub stream_url: String,
    pub page_url: Option<String>,
    pub label: Option<String>,
    pub release_title: Option<String>,
}

pub const DISCOVER_PREFIX: &str = "discover:";

#[must_use]
pub fn is_discover_id(id: Option<&str>) -> bool {
    id.is_some_and(|id| id.starts_with(DISCOVER_PREFIX))
}

/// What a store preview needs to play like a collection track.
#[derive(Debug, Clone, Copy)]
pub struct DiscoverPreview<'a> {
    /// "bandcamp:&lt;trackId&gt;": the part before the first ':' is the source.
    pub track_key: &'a str,
    pub title: &'a str,
    pub artist: &'a str,
    pub duration: f64,
    pub stream_url: &'a str,
    pub page_url: Option<&'a str>,
    pub label: Option<&'a str>,
    pub release_title: Option<&'a str>,
}

/// `PlayableItem.Discover`.
#[must_use]
pub fn discover(p: DiscoverPreview<'_>) -> FileEntry {
    let display = format!("{} – {}", p.artist, p.title);
    FileEntry {
        drive_file_id: format!("{DISCOVER_PREFIX}{}", p.track_key),
        drive_file_name: p.title.to_owned(),
        entry_title: display.clone(),
        track: Some(Track {
            title: Some(display),
            artist: Some(p.artist.to_owned()),
            label: p.label.map(str::to_owned),
            playtime_float: if p.duration > 0.0 {
                Some(p.duration)
            } else {
                None
            },
            ..Track::default()
        }),
        release: p.release_title.map(str::to_owned),
        external: Some(PlayableSource {
            source: p.track_key.split(':').next().unwrap_or("").to_owned(),
            stream_url: p.stream_url.to_owned(),
            page_url: p.page_url.map(str::to_owned),
            label: p.label.map(str::to_owned),
            release_title: p.release_title.map(str::to_owned),
        }),
        ..FileEntry::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_discover_preview_is_a_file_entry_without_drive_capabilities() {
        let f = discover(DiscoverPreview {
            track_key: "bandcamp:42",
            title: "Patch Hell",
            artist: "Tengri",
            duration: 0.0,
            stream_url: "/api/proxy/discover/bandcamp/42",
            page_url: None,
            label: Some("Forest"),
            release_title: None,
        });
        assert_eq!(f.drive_file_id, "discover:bandcamp:42");
        assert_eq!(f.title(), Some("Tengri – Patch Hell"));
        assert_eq!(f.playtime_float(), None);
        assert_eq!(
            f.external.as_ref().map(|e| e.source.as_str()),
            Some("bandcamp")
        );
        assert!(f.is_playable() && !f.can_cache() && !f.can_waveform() && !f.can_cast());
        assert!(is_discover_id(Some(&f.drive_file_id)));
        assert!(!is_discover_id(None));
    }
}
