//! Reading Traktor's `collection.nml`: the parser's model (traktor-nml-parser
//! 0.0.11, ported with its quirks) plus what the app reads itself (`CollectionService`):
//! every playlist ENTRY, and the COLOR, RANKING, ALBUM, PLAYCOUNT and LAST_PLAYED
//! the parser leaves out. See the header of `tests/e2e/fixtures/collection.nml`
//! for the path rules.

mod collection;
mod snapshot;
mod track;
pub(crate) mod xml;

pub use collection::{Collection, Folder, Playlist, TrackExtras};
pub use snapshot::{CollectionSnapshot, EntryData};
pub use track::{CuePoint, CuePointType, Track, normalize_path};

/// The file the app looks for in Drive.
pub const COLLECTION_FILE_NAME: &str = "collection.nml";

/// Traktor's own root node: a container, not a folder the user made.
pub const TRAKTOR_ROOT_NODE_NAME: &str = "$ROOT";

/// `localStorage` key of a collection.nml the user picked. v2 abandons the old
/// key, which held automatically resolved ids too.
pub const PICKED_FILE_STORAGE_KEY: &str = "collection_file_id_v2";

/// Cache key of the [`CollectionSnapshot`].
pub const SNAPSHOT_CACHE_KEY: &str = "collection-snapshot:v1";

/// Why a collection.nml could not be read. Every case also fails the .NET load.
#[derive(Debug, thiserror::Error)]
pub enum NmlError {
    /// Drive answered with something else (a JSON error body, say).
    #[error("{COLLECTION_FILE_NAME} is not Traktor XML. First bytes: {first_bytes}")]
    NotNml { first_bytes: String },
    #[error("collection.nml is not valid UTF-8")]
    InvalidUtf8,
    #[error("collection.nml is not well-formed XML: {0}")]
    Xml(String),
    #[error("collection.nml has no NML root element")]
    MissingRoot,
    #[error("collection.nml has no PLAYLISTS element")]
    MissingPlaylists,
    #[error("collection.nml has {0} $ROOT folders, not one")]
    RootFolder(usize),
    /// The parser's track map is a dictionary by path, so a second entry with the same path fails the load.
    #[error("two collection entries have the path {0}")]
    DuplicatePath(String),
    #[error("a playlist node has no PLAYLIST element")]
    MissingPlaylistElement,
    #[error("{element} without {attribute}")]
    MissingAttribute {
        element: &'static str,
        attribute: &'static str,
    },
    #[error("{attribute}=\"{value}\" is not a number")]
    BadNumber {
        attribute: &'static str,
        value: String,
    },
}

/// Checked before parsing, so a Drive error body is reported as one rather than as bad XML.
#[must_use]
pub fn looks_like_nml(content: &str) -> bool {
    content.trim_start().starts_with('<')
}

/// The first `max` UTF-16 units of `s`, with "…" when it was cut.
#[must_use]
pub fn truncate(s: &str, max: usize) -> String {
    let mut units = 0;
    for (i, c) in s.char_indices() {
        units += c.len_utf16();
        if units > max {
            return format!("{}…", &s[..i]);
        }
    }
    s.to_owned()
}

/// The e2e fixture, `tests/e2e/fixtures/collection.nml`, parsed.
#[cfg(test)]
pub(crate) fn fixture_collection() -> Collection {
    Collection::parse(include_str!(
        "../../../../tests/e2e/fixtures/collection.nml"
    ))
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::EntryKind;

    #[test]
    fn the_fixture_parses_like_the_dotnet_app_reads_it() {
        let c = fixture_collection();

        // 19 entries; the parser drops silent.wav and the stream (no FILE).
        assert_eq!(c.collection_track_count, 17);
        assert_eq!(c.collection_tracks()[0].path, "Music/Sets/alpha.wav");
        assert_eq!(c.collection_tracks()[0].bpm, Some(128.000_06));
        assert!(
            c.collection_tracks()
                .iter()
                .all(|t| !t.path.contains("silent") && !t.path.is_empty())
        );

        let folder_names: Vec<_> = c.folders.iter().map(|f| f.name.as_deref()).collect();
        assert_eq!(
            folder_names,
            [Some("$ROOT"), Some("My Sets"), Some("Archive")]
        );
        let roots: Vec<_> = c.root_playlists().map(|p| p.name.as_str()).collect();
        assert_eq!(
            roots,
            [
                "Root Level Playlist",
                "Gig Prep",
                "Gig Night",
                "Recorded sets"
            ]
        );
        let sidebar: Vec<_> = c
            .sidebar_folders()
            .filter_map(|f| f.name.as_deref())
            .collect();
        assert_eq!(sidebar, ["My Sets", "Archive"]);

        let psytech = c
            .playlist_by_uuid("0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a")
            .unwrap();
        let paths: Vec<_> = c
            .playlist_tracks(psytech)
            .map(|t| t.path.as_str())
            .collect();
        assert_eq!(
            paths,
            [
                "Music/Sets/alpha.wav",
                "Music/Sets/beta.wav",
                "Music/Sets/gamma.wav",
                "Music/Archive/alpha.wav"
            ]
        );
        assert_eq!(psytech.entries, 4);
        let empty = c
            .playlist_by_uuid("0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5b")
            .unwrap();
        assert!(empty.tracks.is_empty());
        assert_eq!(
            c.playlist_entries("0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5b")
                .map(<[_]>::len),
            Some(0)
        );
        assert!(c.playlist_entries("nope").is_none());
    }

    #[test]
    fn gig_night_keeps_every_entry_the_parser_drops() {
        let c = fixture_collection();
        let gig_night = c
            .playlist_by_uuid("0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f67")
            .unwrap();
        // The parser keeps gig-one, gig-two, gig-local, gig-one and gig-three only.
        assert_eq!(gig_night.tracks.len(), 5);

        let entries = c
            .playlist_entries("0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f67")
            .unwrap();
        let rows: Vec<_> = entries
            .iter()
            .map(|e| (e.position, e.kind, e.title.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                (1, EntryKind::Track, "Gig One"),
                (2, EntryKind::Separator, "==== Part 2"),
                (3, EntryKind::Track, "Gig Two"),
                (4, EntryKind::Streaming, "Stream Only"),
                (5, EntryKind::Track, "Cafe Accent"),
                (6, EntryKind::NotInCollection, "vanished-dub"),
                (7, EntryKind::Track, "USB Anthem"),
                (8, EntryKind::Track, "Gig Local Only"),
                (9, EntryKind::Track, "Gig One"),
                (10, EntryKind::Track, "Gig Three"),
            ]
        );
        // Both Gig One rows share the collection's track; the separator is an entry-only track.
        assert_eq!(entries[0].track, entries[8].track);
        assert!(entries[0].track.unwrap() < c.collection_track_count);
        assert!(entries[1].track.unwrap() >= c.collection_track_count);
        assert_eq!(
            c.entry_track(&entries[4]).map(|t| t.path.as_str()),
            Some("Music/Gig/Cafe\u{301} Noir.wav")
        );
        assert_eq!(
            c.entry_track(&entries[6]).map(|t| t.path.as_str()),
            Some("Music/usb-anthem.mp3")
        );
        assert_eq!(entries[5].track, None);
        // Only the separator and the stream are entry-only tracks.
        assert_eq!(c.tracks.len(), 19);
    }

    #[test]
    fn extras_and_last_added() {
        let c = fixture_collection();
        let by_path = |p: &str| c.collection_tracks().iter().find(|t| t.path == p);
        let alpha = by_path("Music/Sets/alpha.wav");
        assert_eq!(c.color_of(alpha), Some(1));
        assert_eq!(c.ranking_of(alpha), Some(255));
        assert_eq!(c.album_of(alpha), Some("Fixture Album"));
        assert_eq!(c.play_count_of(alpha), 0);
        assert_eq!(c.last_played_of(alpha), None);
        assert_eq!(c.ranking_of(by_path("Music/Archive/alpha.wav")), Some(60));
        assert_eq!(c.ranking_of(by_path("Music/Sets/gamma.wav")), Some(0));
        assert_eq!(c.color_of(by_path("Music/Archive/delta.wav")), None);
        assert_eq!(c.color_of(None), None);
        assert_eq!(
            c.extras.get("Music/Gig/silent.wav").and_then(|x| x.color),
            Some(1)
        );
        assert_eq!(
            c.last_added().and_then(|t| t.title.as_deref()),
            Some("C4 2026-08-16")
        );
    }

    #[test]
    fn the_snapshot_round_trips_in_the_dotnet_shape() {
        let c = fixture_collection();
        let modified = crate::time::DateTimeOffset::utc(2026, 8, 17, 10, 0, 0).unwrap();
        let bytes = CollectionSnapshot::capture("file-1", modified, &c).to_utf8();
        let json = String::from_utf8(bytes.clone()).unwrap();
        assert!(json.starts_with(r#"{"V":2,"FileId":"file-1","ModifiedTime":"2026-08-17T10:00:00+00:00","Tracks":[{"Path":"Music/Sets/alpha.wav","Title":"Alpha Drift""#));
        assert!(json.contains(r#""CollectionTrackCount":17"#));
        assert!(json.contains(r#"{"P":2,"K":"Macintosh HD/:Music/:Gig/:silent.wav","Kind":1,"T":17,"Title":"==== Part 2"}"#));
        assert!(json.contains(
            r#""Extras":{"0":{"Color":1,"Ranking":255,"Album":"Fixture Album","PlayCount":0}"#
        ));

        let back = CollectionSnapshot::from_utf8(&bytes).unwrap();
        assert!(back.is_of("file-1", modified));
        assert!(!back.is_of("file-2", modified));
        assert_eq!(back.restore(), c);
        assert!(CollectionSnapshot::from_utf8(b"{not json").is_none());
    }

    #[test]
    fn what_fails_the_dotnet_load_fails_here() {
        let nml = |body: &str| format!("<NML VERSION=\"19\">{body}</NML>");
        let root = r#"<PLAYLISTS><NODE TYPE="FOLDER" NAME="$ROOT"><SUBNODES/></NODE></PLAYLISTS>"#;
        let entry = |file: &str| format!(r#"<ENTRY><LOCATION DIR="/:a/:" FILE="{file}"/></ENTRY>"#);

        assert!(Collection::parse(&nml(root)).is_ok());
        assert!(matches!(
            Collection::parse("{\"error\":404}"),
            Err(NmlError::NotNml { .. })
        ));
        assert!(matches!(
            Collection::parse("<OTHER/>"),
            Err(NmlError::MissingRoot)
        ));
        assert!(matches!(
            Collection::parse(&nml("")),
            Err(NmlError::MissingPlaylists)
        ));
        assert!(matches!(
            Collection::parse(&nml("<PLAYLISTS/>")),
            Err(NmlError::RootFolder(0))
        ));
        let dup = nml(&format!(
            "<COLLECTION>{}{}</COLLECTION>{root}",
            entry("x.mp3"),
            entry("x.mp3")
        ));
        assert!(
            matches!(Collection::parse(&dup), Err(NmlError::DuplicatePath(p)) if p == "a/x.mp3")
        );
        // Two "silent" entries share no map slot: they are dropped before it.
        let silent = nml(&format!(
            "<COLLECTION>{}{}</COLLECTION>{root}",
            entry("silent.wav"),
            entry("silent.wav")
        ));
        assert!(Collection::parse(&silent).is_ok());
        let no_entries = r#"<PLAYLISTS><NODE TYPE="FOLDER" NAME="$ROOT"><SUBNODES><NODE TYPE="PLAYLIST" NAME="p"><PLAYLIST UUID="u"/></NODE></SUBNODES></NODE></PLAYLISTS>"#;
        assert!(matches!(
            Collection::parse(&nml(no_entries)),
            Err(NmlError::MissingAttribute { .. })
        ));
        assert!(Collection::parse_bytes(b"\xEF\xBB\xBF<NML><PLAYLISTS><NODE TYPE=\"FOLDER\" NAME=\"$ROOT\"/></PLAYLISTS></NML>").is_ok());
        assert!(matches!(
            Collection::parse_bytes(b"<NML \xFF/>"),
            Err(NmlError::InvalidUtf8)
        ));
    }

    #[test]
    fn shape_check_and_truncate() {
        assert!(looks_like_nml("  \n<?xml"));
        assert!(!looks_like_nml("{\"error\":404}"));
        assert_eq!(truncate("abcdef", 3), "abc…");
        assert_eq!(truncate("abc", 3), "abc");
    }
}
