//! The parsed collection: `Collection.FromXml`, `Folder.FromXml` and
//! `Playlist.FromXml` from the parser, and the pure parts of `CollectionService`.
//!
//! The parser shares one `Track` object between the collection, its playlists
//! and their entries. Here tracks live once in [`Collection::tracks`] and
//! everything else holds an index into it, which is also how the snapshot
//! stores them.

use std::collections::HashMap;

use chrono::NaiveDate;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use super::xml::{self, Element};
use super::{NmlError, TRAKTOR_ROOT_NODE_NAME, Track, normalize_path, track::xml_int};
use crate::models::playlist_entry::{self, PlaylistEntry};
use crate::models::track_date;
use crate::text::{contains_ignore_case, eq_ignore_case, is_null_or_white_space};

/// A folder of the playlist tree. Serialised as the snapshot's `FolderData`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Folder {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The parser looks for sub-folders as direct NODE children rather than under
    /// SUBNODES, so in a real NML this is always empty. Kept as it is.
    #[serde(default)]
    pub folders: Vec<Folder>,
    #[serde(default)]
    pub playlists: Vec<Playlist>,
}

/// A playlist as the parser models it. Serialised as the snapshot's `PlaylistData`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Playlist {
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub name: String,
    /// PLAYLIST ENTRIES, as Traktor counted them.
    #[serde(default)]
    pub entries: i32,
    /// Indexes into [`Collection::tracks`] of the entries the parser matched:
    /// only collection tracks, so never a separator, a stream or another volume.
    #[serde(default)]
    pub tracks: Vec<usize>,
}

/// What the app reads from an ENTRY that the parser does not. Serialised as the
/// snapshot's `ExtrasData`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TrackExtras {
    /// INFO COLOR: 1 red, 2 orange, 3 yellow, 4 green, 5 blue, 6 violet, 7 magenta.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<i32>,
    /// INFO RANKING: 0-255, 51 per star. Not INFO RATING, which is the free-text "Comment 2".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ranking: Option<i32>,
    /// ALBUM TITLE.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    /// INFO PLAYCOUNT, 0 when absent.
    #[serde(default)]
    pub play_count: i32,
    /// INFO LAST_PLAYED ("2026/10/11"), raw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_played: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Collection {
    /// Every track: the parser's collection tracks first, in document order, then
    /// any track only a playlist entry refers to (a separator, a stream).
    pub tracks: Vec<Track>,
    /// How many of [`Self::tracks`] are the parser's `Collection.Tracks`.
    pub collection_track_count: usize,
    /// `$ROOT` first, then the folders directly under it.
    pub folders: Vec<Folder>,
    /// Every playlist's entries by PLAYLIST UUID, including the ones
    /// `Playlist::tracks` leaves out.
    pub entries: IndexMap<String, Vec<PlaylistEntry>>,
    /// By [`Track::path`].
    pub extras: HashMap<String, TrackExtras>,
}

impl Collection {
    /// Parses a collection.nml, as `CollectionService.LoadAsync` does after the download.
    ///
    /// # Errors
    /// Whatever fails the .NET load: not XML, no NML root, no single `$ROOT`, two
    /// entries with one path, a cue without HOTCUE, a malformed number.
    pub fn parse(content: &str) -> Result<Self, NmlError> {
        if !super::looks_like_nml(content) {
            return Err(NmlError::NotNml {
                first_bytes: super::truncate(content, 200),
            });
        }
        let root = xml::parse(content)?;
        if root.name != "NML" {
            return Err(NmlError::MissingRoot);
        }

        let (mut tracks, folders) = parser_collection(&root)?;
        let collection_track_count = tracks.len();
        let extras = read_track_extras(&root);
        let mut entries = playlist_entry::read(&root, &mut tracks);
        compact_entry_tracks(&mut tracks, collection_track_count, &mut entries);

        Ok(Self {
            tracks,
            collection_track_count,
            folders,
            entries,
            extras,
        })
    }

    /// [`Self::parse`] over bytes from Drive: UTF-8, with or without a byte order mark.
    ///
    /// # Errors
    /// As [`Self::parse`], and [`NmlError::InvalidUtf8`].
    pub fn parse_bytes(bytes: &[u8]) -> Result<Self, NmlError> {
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        Self::parse(std::str::from_utf8(bytes).map_err(|_| NmlError::InvalidUtf8)?)
    }

    /// The parser's `Collection.Tracks`.
    #[must_use]
    pub fn collection_tracks(&self) -> &[Track] {
        &self.tracks[..self.collection_track_count.min(self.tracks.len())]
    }

    #[must_use]
    pub fn track(&self, index: usize) -> Option<&Track> {
        self.tracks.get(index)
    }

    /// A playlist's matched tracks, in order.
    pub fn playlist_tracks<'a>(
        &'a self,
        playlist: &'a Playlist,
    ) -> impl Iterator<Item = &'a Track> + 'a {
        playlist.tracks.iter().filter_map(|&i| self.tracks.get(i))
    }

    /// The track a playlist entry points at.
    #[must_use]
    pub fn entry_track(&self, entry: &PlaylistEntry) -> Option<&Track> {
        entry.track.and_then(|i| self.tracks.get(i))
    }

    /// Every playlist of every listed folder, `$ROOT` first.
    pub fn all_playlists(&self) -> impl Iterator<Item = &Playlist> {
        self.folders.iter().flat_map(|f| f.playlists.iter())
    }

    /// Folders worth a place in the sidebar: not `$ROOT`, and not empty.
    pub fn sidebar_folders(&self) -> impl Iterator<Item = &Folder> {
        self.folders.iter().filter(|f| {
            f.name.as_deref() != Some(TRAKTOR_ROOT_NODE_NAME) && !f.playlists.is_empty()
        })
    }

    /// Playlists sitting directly under `$ROOT`, which have no folder of their own.
    pub fn root_playlists(&self) -> impl Iterator<Item = &Playlist> {
        self.folders
            .iter()
            .filter(|f| f.name.as_deref() == Some(TRAKTOR_ROOT_NODE_NAME))
            .flat_map(|f| f.playlists.iter())
    }

    #[must_use]
    pub fn playlist_by_uuid(&self, uuid: &str) -> Option<&Playlist> {
        self.all_playlists().find(|p| p.uuid == uuid)
    }

    /// Every ENTRY of the playlist, in Traktor's order. `None` when there is no such playlist.
    #[must_use]
    pub fn playlist_entries(&self, uuid: &str) -> Option<&[PlaylistEntry]> {
        self.entries.get(uuid).map(Vec::as_slice)
    }

    fn extras_of(&self, track: Option<&Track>) -> Option<&TrackExtras> {
        track.and_then(|t| self.extras.get(&t.path))
    }

    /// Traktor's track color, 1 red .. 7 magenta.
    #[must_use]
    pub fn color_of(&self, track: Option<&Track>) -> Option<i32> {
        self.extras_of(track).and_then(|x| x.color)
    }

    /// Traktor's star rating, 0-255, 51 per star.
    #[must_use]
    pub fn ranking_of(&self, track: Option<&Track>) -> Option<i32> {
        self.extras_of(track).and_then(|x| x.ranking)
    }

    /// The release (album) title.
    #[must_use]
    pub fn album_of(&self, track: Option<&Track>) -> Option<&str> {
        self.extras_of(track).and_then(|x| x.album.as_deref())
    }

    /// INFO PLAYCOUNT, 0 when absent. Track discovery ranks seeds by it.
    #[must_use]
    pub fn play_count_of(&self, track: Option<&Track>) -> i32 {
        self.extras_of(track).map_or(0, |x| x.play_count)
    }

    /// INFO LAST_PLAYED, raw. `None` when never played.
    #[must_use]
    pub fn last_played_of(&self, track: Option<&Track>) -> Option<&str> {
        self.extras_of(track).and_then(|x| x.last_played.as_deref())
    }

    /// The most recently imported track in the whole collection; the first of a tie.
    #[must_use]
    pub fn last_added(&self) -> Option<&Track> {
        let mut best: Option<(&Track, NaiveDate)> = None;
        for t in self.collection_tracks() {
            if let Some(d) = track_date::parse(t.import_date.as_deref())
                && best.is_none_or(|(_, b)| d > b)
            {
                best = Some((t, d));
            }
        }
        best.map(|(t, _)| t)
    }
}

/// `Collection.FromXml`: the track map and the folder list.
fn parser_collection(root: &Element) -> Result<(Vec<Track>, Vec<Folder>), NmlError> {
    let mut by_path: IndexMap<String, Track> = IndexMap::new();
    if let Some(collection) = root.element("COLLECTION") {
        for entry in collection.elements("ENTRY") {
            let track = Track::from_xml(entry)?;
            if is_null_or_white_space(Some(&track.path))
                || contains_ignore_case(&track.path, "silent")
            {
                continue;
            }
            if by_path.contains_key(&track.path) {
                return Err(NmlError::DuplicatePath(track.path));
            }
            by_path.insert(track.path.clone(), track);
        }
    }
    let index: HashMap<&str, usize> = by_path
        .keys()
        .enumerate()
        .map(|(i, k)| (k.as_str(), i))
        .collect();

    let playlists = root
        .element("PLAYLISTS")
        .ok_or(NmlError::MissingPlaylists)?;
    let roots: Vec<&Element> = playlists
        .elements("NODE")
        .filter(|n| {
            n.attr("TYPE") == Some("FOLDER") && n.attr("NAME") == Some(TRAKTOR_ROOT_NODE_NAME)
        })
        .collect();
    let [root_folder] = roots.as_slice() else {
        return Err(NmlError::RootFolder(roots.len()));
    };

    let mut folders = vec![folder_from_xml(root_folder, &index)?];
    for sub in root_folder
        .elements("SUBNODES")
        .flat_map(|s| s.elements("NODE"))
    {
        if sub
            .attr("TYPE")
            .is_some_and(|t| eq_ignore_case(t, "FOLDER"))
        {
            folders.push(folder_from_xml(sub, &index)?);
        }
    }

    let tracks = by_path.into_values().collect();
    Ok((tracks, folders))
}

/// `Folder.FromXml`.
fn folder_from_xml(node: &Element, index: &HashMap<&str, usize>) -> Result<Folder, NmlError> {
    let is = |n: &Element, kind: &str| n.attr("TYPE").is_some_and(|t| eq_ignore_case(t, kind));
    let folders = node
        .elements("NODE")
        .filter(|n| is(n, "FOLDER"))
        .map(|n| folder_from_xml(n, index))
        .collect::<Result<_, _>>()?;
    let playlists = node
        .elements("SUBNODES")
        .flat_map(|s| s.elements("NODE"))
        .filter(|n| is(n, "PLAYLIST"))
        .map(|n| playlist_from_xml(n, index))
        .collect::<Result<_, _>>()?;
    Ok(Folder {
        name: node.attr("NAME").map(str::to_owned),
        folders,
        playlists,
    })
}

/// `Playlist.FromXml`.
fn playlist_from_xml(node: &Element, index: &HashMap<&str, usize>) -> Result<Playlist, NmlError> {
    let list = node
        .element("PLAYLIST")
        .ok_or(NmlError::MissingPlaylistElement)?;
    let entries = xml_int(list, "ENTRIES")?.ok_or(NmlError::MissingAttribute {
        element: "PLAYLIST",
        attribute: "ENTRIES",
    })?;
    let tracks = list
        .elements("ENTRY")
        .filter_map(|e| e.element("PRIMARYKEY").and_then(|p| p.attr("KEY")))
        .filter(|k| !k.is_empty())
        .filter_map(|k| index.get(normalize_path(k).as_str()).copied())
        .collect();
    Ok(Playlist {
        uuid: list.attr("UUID").unwrap_or("").to_owned(),
        name: node.attr("NAME").unwrap_or("").to_owned(),
        entries,
        tracks,
    })
}

/// `CollectionService.ReadTrackExtras`, keyed by the path normalised as the parser does it.
fn read_track_extras(root: &Element) -> HashMap<String, TrackExtras> {
    let mut extras = HashMap::new();
    for entry in root
        .element("COLLECTION")
        .into_iter()
        .flat_map(|c| c.elements("ENTRY"))
    {
        let info = entry.element("INFO");
        let int = |name: &str| {
            info.and_then(|i| i.attr(name))
                .and_then(|v| v.trim().parse::<i32>().ok())
        };
        let text = |v: Option<&str>| {
            v.filter(|s| !is_null_or_white_space(Some(s)))
                .map(str::to_owned)
        };

        let x = TrackExtras {
            color: int("COLOR").filter(|c| (1..=7).contains(c)),
            ranking: int("RANKING").filter(|r| (0..=255).contains(r)),
            album: text(entry.element("ALBUM").and_then(|a| a.attr("TITLE"))),
            play_count: int("PLAYCOUNT").filter(|p| *p > 0).unwrap_or(0),
            last_played: text(info.and_then(|i| i.attr("LAST_PLAYED"))),
        };
        if x == TrackExtras::default() {
            continue;
        }

        let location = entry.element("LOCATION");
        let attr = |name: &str| location.and_then(|l| l.attr(name)).unwrap_or("");
        let path = normalize_path(&format!("{}{}", attr("DIR"), attr("FILE")));
        if !path.is_empty() {
            extras.insert(path, x);
        }
    }
    extras
}

/// Keeps only the entry-only tracks some entry refers to, in the order the
/// entries first refer to them: the track list the snapshot holds.
fn compact_entry_tracks(
    tracks: &mut Vec<Track>,
    keep: usize,
    entries: &mut IndexMap<String, Vec<PlaylistEntry>>,
) {
    let mut extra = tracks
        .split_off(keep)
        .into_iter()
        .map(Some)
        .collect::<Vec<_>>();
    let mut moved: HashMap<usize, usize> = HashMap::new();
    for entry in entries.values_mut().flatten() {
        let Some(old) = entry.track.filter(|&i| i >= keep) else {
            continue;
        };
        let new = match moved.get(&old) {
            Some(&n) => n,
            None => {
                let Some(t) = extra.get_mut(old - keep).and_then(Option::take) else {
                    continue;
                };
                tracks.push(t);
                moved.insert(old, tracks.len() - 1);
                tracks.len() - 1
            }
        };
        entry.track = Some(new);
    }
}
