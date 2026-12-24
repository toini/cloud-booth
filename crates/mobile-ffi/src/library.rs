//! What the media browse tree shows, built from the parsed collection and the Drive index: the
//! recorded sets, the playlist folders, and every playlist's entries with their Drive files.

use serde::{Deserialize, Serialize};
use tgd_core::models::EntryKind;
use tgd_core::nml::{Collection, CuePointType, Playlist as NmlPlaylist, Track};

use crate::drive::DriveIndex;

/// A playable track: a collection track with a Drive file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, uniffi::Record)]
pub struct MediaTrack {
    pub file_id: String,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub genre: Option<String>,
    pub mime_type: String,
    pub duration_ms: Option<u64>,
    pub bpm: Option<f32>,
    /// Where the beatgrid starts (`CUE_V2 TYPE="4"`), in ms: with `bpm`, what the DJ engine beat-matches on.
    pub grid_ms: Option<f64>,
    pub musical_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, uniffi::Enum)]
pub enum MediaEntryKind {
    /// A collection track with a Drive file: `track` is set.
    Playable,
    /// A collection track Drive has no file for.
    Unresolved,
    /// A "==== Part 2" divider. Never played.
    Separator,
    /// A Beatport or Beatsource stream.
    Streaming,
    /// The key matches nothing in the collection.
    NotInCollection,
}

/// One row of a playlist, numbered as Traktor numbers it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, uniffi::Record)]
pub struct MediaEntry {
    pub position: i32,
    pub title: String,
    pub kind: MediaEntryKind,
    pub track: Option<MediaTrack>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, uniffi::Record)]
pub struct MediaPlaylist {
    pub uuid: String,
    pub name: String,
    pub entries: Vec<MediaEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, uniffi::Record)]
pub struct MediaFolder {
    pub name: String,
    pub playlists: Vec<MediaPlaylist>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, uniffi::Record)]
pub struct MediaLibrary {
    /// The Drive file the collection was read from.
    pub collection_file_id: String,
    /// Recorded DJ sets with a Drive file, newest import first.
    pub sets: Vec<MediaTrack>,
    /// Folders under Traktor's `$ROOT`, in Traktor's order, empty ones left out.
    pub folders: Vec<MediaFolder>,
    /// Playlists directly under `$ROOT`.
    pub root_playlists: Vec<MediaPlaylist>,
    /// How many collection tracks have a Drive file.
    pub playable_track_count: u32,
}

/// Bump when the stored shape, or what [`build`] derives, changes: an older file is then a miss.
const STORED_VERSION: u32 = 1;

#[derive(Deserialize)]
struct Stored {
    v: u32,
    library: MediaLibrary,
}

#[derive(Serialize)]
struct StoredRef<'a> {
    v: u32,
    library: &'a MediaLibrary,
}

/// The library as bytes, for the device's own copy (ADR 20261220-17, amendment 2026-12-22).
#[must_use]
pub fn encode(library: &MediaLibrary) -> Option<Vec<u8>> {
    serde_json::to_vec(&StoredRef {
        v: STORED_VERSION,
        library,
    })
    .ok()
}

/// What [`encode`] wrote; `None` for anything unreadable or of another version.
#[must_use]
pub fn decode(bytes: &[u8]) -> Option<MediaLibrary> {
    serde_json::from_slice::<Stored>(bytes)
        .ok()
        .filter(|s| s.v == STORED_VERSION)
        .map(|s| s.library)
}

/// The web app's `IsRecording` (Playlist.razor): where Traktor and Toni keep set recordings.
#[must_use]
pub fn is_recording(path: &str) -> bool {
    let p = path.to_lowercase();
    ["/setit/", "/gig preparation/", "/recordings/"]
        .iter()
        .any(|d| p.contains(d))
}

fn file_title(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.')
        .map_or(name, |(stem, _)| stem)
        .to_owned()
}

fn non_empty(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(crate) fn media_track(
    collection: &Collection,
    track: &Track,
    index: &DriveIndex,
) -> Option<MediaTrack> {
    let file = index.resolve(&track.path)?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let duration_ms = track
        .playtime_float
        .or(track.playtime.map(f64::from))
        .filter(|s| *s > 0.0)
        .map(|s| (s * 1000.0) as u64);
    Some(MediaTrack {
        file_id: file.id.clone(),
        title: non_empty(track.title.as_deref()).unwrap_or_else(|| file_title(&track.path)),
        artist: non_empty(track.artist.as_deref()),
        album: non_empty(collection.album_of(Some(track))),
        genre: non_empty(track.genre.as_deref()),
        mime_type: file.mime_type.clone(),
        duration_ms,
        bpm: track.bpm.filter(|b| *b > 0.0),
        grid_ms: track
            .cue_points
            .iter()
            .find(|c| c.kind == CuePointType::AutoGrid)
            .map(|c| c.start),
        musical_key: non_empty(track.key.as_deref()),
    })
}

fn playlist(collection: &Collection, p: &NmlPlaylist, index: &DriveIndex) -> MediaPlaylist {
    let entries = collection
        .playlist_entries(&p.uuid)
        .unwrap_or_default()
        .iter()
        .map(|e| {
            let track = collection.entry_track(e);
            let resolved = match e.kind {
                EntryKind::Track => track.and_then(|t| media_track(collection, t, index)),
                _ => None,
            };
            let kind = match (e.kind, &resolved) {
                (EntryKind::Track, Some(_)) => MediaEntryKind::Playable,
                (EntryKind::Track, None) => MediaEntryKind::Unresolved,
                (EntryKind::Separator, _) => MediaEntryKind::Separator,
                (EntryKind::Streaming, _) => MediaEntryKind::Streaming,
                (EntryKind::NotInCollection, _) => MediaEntryKind::NotInCollection,
            };
            let title = resolved.as_ref().map_or_else(
                || {
                    non_empty(track.and_then(|t| t.title.as_deref()))
                        .unwrap_or_else(|| e.title.clone())
                },
                |t| t.title.clone(),
            );
            MediaEntry {
                position: e.position,
                title,
                kind,
                track: resolved,
            }
        })
        .collect();
    MediaPlaylist {
        uuid: p.uuid.clone(),
        name: p.name.clone(),
        entries,
    }
}

#[must_use]
pub fn build(
    collection: &Collection,
    index: &DriveIndex,
    collection_file_id: &str,
) -> MediaLibrary {
    let mut recordings: Vec<(&Track, MediaTrack)> = collection
        .collection_tracks()
        .iter()
        .filter(|t| is_recording(&t.path))
        .filter_map(|t| media_track(collection, t, index).map(|m| (t, m)))
        .collect();
    recordings.sort_by(|(a, am), (b, bm)| {
        let date = |t: &Track| tgd_core::models::track_date::parse(t.import_date.as_deref());
        date(b).cmp(&date(a)).then_with(|| am.title.cmp(&bm.title))
    });
    let playable = collection
        .collection_tracks()
        .iter()
        .filter(|t| index.resolve(&t.path).is_some())
        .count();
    MediaLibrary {
        collection_file_id: collection_file_id.to_owned(),
        sets: recordings.into_iter().map(|(_, m)| m).collect(),
        folders: collection
            .sidebar_folders()
            .map(|f| MediaFolder {
                name: f.name.clone().unwrap_or_default(),
                playlists: f
                    .playlists
                    .iter()
                    .map(|p| playlist(collection, p, index))
                    .collect(),
            })
            .collect(),
        root_playlists: collection
            .root_playlists()
            .map(|p| playlist(collection, p, index))
            .collect(),
        playable_track_count: u32::try_from(playable).unwrap_or(u32::MAX),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;
    use crate::drive::DriveFile;

    pub(crate) const FIXTURE: &str = include_str!("../../../tests/e2e/fixtures/collection.nml");

    /// drive-mock.ts's DRIVE_FILES and DRIVE_FOLDERS.
    pub(crate) fn fixture_index() -> DriveIndex {
        let f = |id: &str, name: &str, mime: &str, parent: &str| DriveFile {
            id: id.into(),
            name: name.into(),
            mime_type: mime.into(),
            parents: vec![parent.into()],
            modified_time: None,
        };
        DriveIndex::new(
            vec![
                f("drive-alpha-sets", "alpha.wav", "audio/wav", "folder-sets"),
                f("drive-beta", "beta.wav", "audio/wav", "folder-sets"),
                f("drive-gamma", "gamma.wav", "audio/wav", "folder-sets"),
                f(
                    "drive-alpha-archive",
                    "alpha.wav",
                    "audio/wav",
                    "folder-archive",
                ),
                f("drive-delta", "delta.wav", "audio/wav", "folder-archive"),
                f(
                    "drive-z11-3",
                    "Z11-3 2021-09-17.mp3",
                    "audio/mpeg",
                    "folder-sets",
                ),
                f(
                    "drive-c4-2026",
                    "C4 2026-08-16.wav",
                    "audio/wav",
                    "folder-sets",
                ),
                f("drive-gig-one", "gig-one.mp3", "audio/mpeg", "folder-gig"),
                f("drive-gig-two", "gig-two.flac", "audio/flac", "folder-gig"),
                f(
                    "drive-gig-three",
                    "gig-three.mp3",
                    "audio/mpeg",
                    "folder-gig",
                ),
                f("drive-silent", "silent.wav", "audio/wav", "folder-gig"),
                f(
                    "drive-cafe",
                    "Caf\u{e9} Noir.wav",
                    "audio/wav",
                    "folder-gig",
                ),
                f("drive-usb", "usb-anthem.mp3", "audio/mpeg", "folder-gig"),
            ],
            [
                ("folder-sets", "Sets"),
                ("folder-archive", "Archive"),
                ("folder-gig", "Gig"),
            ]
            .map(|(a, b)| (a.to_owned(), b.to_owned())),
        )
    }

    fn library() -> MediaLibrary {
        build(
            &Collection::parse(FIXTURE).unwrap(),
            &fixture_index(),
            "nml-v441",
        )
    }

    fn find<'a>(lib: &'a MediaLibrary, name: &str) -> &'a MediaPlaylist {
        lib.folders
            .iter()
            .flat_map(|f| f.playlists.iter())
            .chain(lib.root_playlists.iter())
            .find(|p| p.name == name)
            .unwrap()
    }

    #[test]
    fn sets_are_the_recordings_drive_has() {
        let lib = library();
        let sets: Vec<(&str, &str)> = lib
            .sets
            .iter()
            .map(|s| (s.file_id.as_str(), s.title.as_str()))
            .collect();
        // Newest import first; the Recordings one (epsilon-local) is not in Drive.
        assert_eq!(
            sets,
            [
                ("drive-c4-2026", "C4 2026-08-16"),
                ("drive-z11-3", "Z11-3 2021-09-17")
            ]
        );
        assert_eq!(lib.sets[0].duration_ms, Some(5_400_000));
    }

    #[test]
    fn gig_night_keeps_every_row_and_resolves_what_the_web_app_resolves() {
        // unresolved-entries.spec.ts's table.
        let lib = library();
        let gig = find(&lib, "Gig Night");
        let rows: Vec<(i32, MediaEntryKind, Option<&str>)> = gig
            .entries
            .iter()
            .map(|e| {
                (
                    e.position,
                    e.kind,
                    e.track.as_ref().map(|t| t.file_id.as_str()),
                )
            })
            .collect();
        use MediaEntryKind::*;
        assert_eq!(
            rows,
            [
                (1, Playable, Some("drive-gig-one")),
                (2, Separator, None),
                (3, Playable, Some("drive-gig-two")),
                (4, Streaming, None),
                (5, Playable, Some("drive-cafe")),
                (6, NotInCollection, None),
                (7, Playable, Some("drive-usb")),
                (8, Unresolved, None),
                (9, Playable, Some("drive-gig-one")),
                (10, Playable, Some("drive-gig-three")),
            ]
        );
    }

    #[test]
    fn tracks_carry_the_beatgrid_the_dj_engine_matches_on() {
        let lib = library();
        let gig = find(&lib, "Gig Night");
        let one = gig.entries[0].track.as_ref().unwrap();
        assert_eq!(one.file_id, "drive-gig-one");
        assert_eq!(one.grid_ms, Some(10.0));
        assert!(one.bpm.is_some());
        let cafe = gig.entries[4].track.as_ref().unwrap();
        assert_eq!(cafe.grid_ms, None, "no AutoGrid cue");
    }

    #[test]
    fn folders_skip_root_and_same_named_files_resolve_by_folder() {
        let lib = library();
        let names: Vec<&str> = lib.folders.iter().map(|f| f.name.as_str()).collect();
        assert!(names.contains(&"My Sets"), "{names:?}");
        assert!(!names.contains(&"$ROOT"));
        assert!(
            lib.root_playlists
                .iter()
                .any(|p| p.name == "Root Level Playlist")
        );
        // The B8 collision: two alpha.wav files, told apart by folder.
        let psytech: Vec<&str> = find(&lib, "Psytech 2024")
            .entries
            .iter()
            .filter_map(|e| e.track.as_ref().map(|t| t.file_id.as_str()))
            .collect();
        assert_eq!(
            psytech,
            [
                "drive-alpha-sets",
                "drive-beta",
                "drive-gamma",
                "drive-alpha-archive"
            ]
        );
    }
}
