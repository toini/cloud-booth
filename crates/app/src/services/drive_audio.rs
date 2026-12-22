//! `DriveAudio`: the one place that knows how an audio element reaches a Drive
//! file. `<audio src>` cannot set an Authorization header, so it goes through
//! the server proxy, which reads the token from a cookie.

use tgd_core::models::FileEntry;

use crate::browser;

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
/// Largest compressed file decoded in the browser for a waveform (ADR 20261018-47 §1).
pub const COMPRESSED_DECODE_CAP_BYTES: i64 = 150 * 1024 * 1024;

/// Uncompressed audio has its waveform sampled with range reads; a compressed
/// file has to be downloaded and decoded.
#[must_use]
pub fn is_uncompressed(file: &FileEntry) -> bool {
    let name = if file.drive_file_name.is_empty() {
        file.track.as_ref().map_or("", |t| t.path.as_str())
    } else {
        file.drive_file_name.as_str()
    };
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".wav") || lower.ends_with(".aif") || lower.ends_with(".aiff")
}

/// File size from the NML (FILESIZE is in KB), else bitrate × length, else unknown.
#[must_use]
pub fn estimated_bytes(file: &FileEntry) -> Option<i64> {
    let track = file.track.as_ref()?;
    if let Some(kb) = track.file_size.filter(|&s| s > 0) {
        return Some(i64::from(kb) * 1024);
    }
    match (
        track.bitrate.filter(|&b| b > 0),
        track.playtime_float.filter(|&p| p > 0.0),
    ) {
        #[allow(clippy::cast_possible_truncation)]
        (Some(bitrate), Some(playtime)) => Some((f64::from(bitrate) / 8.0 * playtime) as i64),
        _ => None,
    }
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
/// Whether a compressed file is small enough to decode for its waveform.
/// Unknown size: trusted only if it is not set-length.
#[must_use]
pub fn can_decode_in_browser(file: &FileEntry) -> bool {
    match estimated_bytes(file) {
        Some(bytes) => bytes <= COMPRESSED_DECODE_CAP_BYTES,
        None => file.playtime_float().unwrap_or(0.0) < 30.0 * 60.0,
    }
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
/// Drive's own media URL, only for `fetch()`, which can send the token as a header.
#[must_use]
pub fn direct_url_for(file_id: &str) -> String {
    format!(
        "https://www.googleapis.com/drive/v3/files/{}?alt=media",
        browser::escape_data(file_id)
    )
}

/// The proxy URL for this browser's own audio element. No token in it.
#[must_use]
pub fn url_for(file_id: &str) -> String {
    format!("/api/proxy/drive/{}", browser::escape_data(file_id))
}

#[cfg(test)]
mod tests {
    use tgd_core::nml::Track;

    use super::*;

    fn entry(
        name: &str,
        size_kb: Option<i32>,
        bitrate: Option<i32>,
        playtime: Option<f64>,
    ) -> FileEntry {
        FileEntry {
            drive_file_name: name.to_owned(),
            track: Some(Track {
                file_size: size_kb,
                bitrate,
                playtime_float: playtime,
                ..Track::default()
            }),
            ..FileEntry::default()
        }
    }

    #[test]
    fn tells_uncompressed_by_extension() {
        assert!(is_uncompressed(&entry("a.WAV", None, None, None)));
        assert!(is_uncompressed(&entry("a.aiff", None, None, None)));
        assert!(!is_uncompressed(&entry("a.mp3", None, None, None)));
    }

    #[test]
    fn estimates_size_and_the_decode_cap() {
        assert_eq!(
            estimated_bytes(&entry("a.mp3", Some(10), None, None)),
            Some(10 * 1024)
        );
        assert_eq!(
            estimated_bytes(&entry("a.mp3", None, Some(320_000), Some(10.0))),
            Some(400_000)
        );
        assert!(can_decode_in_browser(&entry(
            "a.mp3",
            None,
            None,
            Some(600.0)
        )));
        assert!(!can_decode_in_browser(&entry(
            "a.mp3",
            None,
            None,
            Some(7200.0)
        )));
        assert!(!can_decode_in_browser(&entry(
            "a.mp3",
            Some(200 * 1024),
            None,
            None
        )));
    }

    #[test]
    fn urls() {
        assert_eq!(url_for("a b"), "/api/proxy/drive/a%20b");
        assert!(direct_url_for("x").ends_with("/files/x?alt=media"));
    }
}
