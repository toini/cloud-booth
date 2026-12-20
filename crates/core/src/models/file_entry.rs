//! `FileEntry`: the player's item. Every Drive-only path asks its capability
//! flags instead of assuming a Drive file, so a discovery preview (a store
//! stream) fits the same queue, player and remote code.

use super::playable_item::PlayableSource;
use super::playlist_entry::EntryKind;
use crate::nml::Track;

#[derive(Debug, Clone, PartialEq)]
pub struct FileEntry {
    pub drive_file_id: String,
    pub drive_file_name: String,
    pub drive_file_mime_type: String,
    pub peaks_url: String,
    pub track: Option<Track>,
    /// 1-based position in the Traktor playlist it was loaded from; 0 outside a playlist.
    pub playlist_index: i32,
    /// Traktor's star rating, INFO RANKING 0-255 (51 per star); `None` when unrated.
    pub ranking: Option<i32>,
    /// The release (album) title, ALBUM TITLE.
    pub release: Option<String>,
    /// What the playlist ENTRY is; anything but `Track` never gets a Drive file.
    pub kind: EntryKind,
    /// Row title when the track has none: the key's file name, or the stream's address.
    pub entry_title: String,
    /// The playlist ENTRY's PRIMARYKEY KEY, as Traktor wrote it.
    pub entry_key: String,
    /// Set for a discovery preview (ADR 20261025-54 §2): a store's stream rather
    /// than a Drive file. `drive_file_id` then holds a synthetic id
    /// ("discover:bandcamp:&lt;trackId&gt;") so the queue and the remote snapshot work unchanged.
    pub external: Option<PlayableSource>,
}

impl Default for FileEntry {
    fn default() -> Self {
        Self {
            drive_file_id: String::new(),
            drive_file_name: String::new(),
            drive_file_mime_type: String::new(),
            peaks_url: String::new(),
            track: None,
            playlist_index: 0,
            ranking: None,
            release: None,
            kind: EntryKind::Track,
            entry_title: String::new(),
            entry_key: String::new(),
            external: None,
        }
    }
}

impl FileEntry {
    /// Has a Drive file, so it gets a play button and a place in the queue.
    #[must_use]
    pub fn is_playable(&self) -> bool {
        self.kind == EntryKind::Track && !self.drive_file_id.is_empty()
    }

    /// Downloadable whole for offline play (prefetch.js). A store stream is not: no CORS.
    #[must_use]
    pub fn can_cache(&self) -> bool {
        self.external.is_none()
    }

    /// Has bytes this browser can read for a waveform. A store stream does not.
    #[must_use]
    pub fn can_waveform(&self) -> bool {
        self.external.is_none()
    }

    /// A Cast device can be handed it. Not a store stream: the TV cannot use our cookie.
    #[must_use]
    pub fn can_cast(&self) -> bool {
        self.external.is_none()
    }

    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.track.as_ref().and_then(|t| t.title.as_deref())
    }

    #[must_use]
    pub fn playtime_float(&self) -> Option<f64> {
        self.track.as_ref().and_then(|t| t.playtime_float)
    }
}
