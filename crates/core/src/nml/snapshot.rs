//! `CollectionSnapshot`: the parsed collection as JSON, so a reload skips the XML.
//!
//! Parsing the XML was the largest single cost of every app start. The snapshot
//! carries the Drive file id and modifiedTime it was made from: a new sync, or a
//! different file picked, is a miss. Same shape as the .NET source-generated
//! JSON: PascalCase properties, nulls left out, enums as numbers.

use std::collections::{BTreeMap, HashMap};

use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{Collection, Folder, Track, TrackExtras};
use crate::models::{EntryKind, PlaylistEntry};
use crate::time::DateTimeOffset;

/// Bump when the shape or what the app derives from the NML changes; an old one is then a miss.
/// 2: extras carry PLAYCOUNT and LAST_PLAYED, for track discovery's seeds.
pub const CURRENT_VERSION: i32 = 2;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct CollectionSnapshot {
    pub v: i32,
    pub file_id: String,
    pub modified_time: DateTimeOffset,
    /// Every track the app holds: the collection's, then any only an entry refers to.
    pub tracks: Vec<Track>,
    /// How many of `tracks` are the collection's.
    pub collection_track_count: usize,
    pub folders: Vec<Folder>,
    pub entries: IndexMap<String, Vec<EntryData>>,
    /// The extras by track index.
    pub extras: BTreeMap<usize, TrackExtras>,
}

/// One playlist ENTRY. `t` is the track index, -1 for none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct EntryData {
    pub p: i32,
    pub k: String,
    #[serde(serialize_with = "kind_out", deserialize_with = "kind_in")]
    pub kind: EntryKind,
    pub t: i64,
    pub title: String,
}

fn kind_out<S: Serializer>(kind: &EntryKind, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_u8(kind.number())
}

fn kind_in<'de, D: Deserializer<'de>>(d: D) -> Result<EntryKind, D::Error> {
    let n = u8::deserialize(d)?;
    EntryKind::from_number(n).ok_or_else(|| serde::de::Error::custom(format!("no entry kind {n}")))
}

impl CollectionSnapshot {
    #[must_use]
    pub fn capture(file_id: &str, modified: DateTimeOffset, collection: &Collection) -> Self {
        let entries = collection
            .entries
            .iter()
            .map(|(uuid, list)| {
                let data = list
                    .iter()
                    .map(|e| EntryData {
                        p: e.position,
                        k: e.key.clone(),
                        kind: e.kind,
                        t: e.track.and_then(|i| i64::try_from(i).ok()).unwrap_or(-1),
                        title: e.title.clone(),
                    })
                    .collect();
                (uuid.clone(), data)
            })
            .collect();
        let extras = collection
            .tracks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| collection.extras.get(&t.path).map(|x| (i, x.clone())))
            .collect();
        Self {
            v: CURRENT_VERSION,
            file_id: file_id.to_owned(),
            modified_time: modified,
            tracks: collection.tracks.clone(),
            collection_track_count: collection.collection_track_count,
            folders: collection.folders.clone(),
            entries,
            extras,
        }
    }

    /// Whether this snapshot is of that very file, as `ReadCacheAsync` checks it.
    #[must_use]
    pub fn is_of(&self, file_id: &str, modified: DateTimeOffset) -> bool {
        self.v == CURRENT_VERSION && self.file_id == file_id && self.modified_time == modified
    }

    #[must_use]
    pub fn restore(self) -> Collection {
        let count = self.tracks.len();
        let at = |i: i64| usize::try_from(i).ok().filter(|&i| i < count);

        let mut folders = self.folders;
        for folder in &mut folders {
            drop_missing(folder, count);
        }
        let entries = self
            .entries
            .into_iter()
            .map(|(uuid, list)| {
                let restored = list
                    .into_iter()
                    .map(|e| PlaylistEntry {
                        position: e.p,
                        key: e.k,
                        kind: e.kind,
                        track: at(e.t),
                        title: e.title,
                    })
                    .collect();
                (uuid, restored)
            })
            .collect();
        let mut extras = HashMap::new();
        for (i, x) in self.extras {
            if let Some(t) = self.tracks.get(i).filter(|t| !t.path.is_empty()) {
                extras.insert(t.path.clone(), x);
            }
        }
        Collection {
            collection_track_count: self.collection_track_count.min(count),
            tracks: self.tracks,
            folders,
            entries,
            extras,
        }
    }

    #[must_use]
    pub fn to_utf8(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// `None` for anything that is not a snapshot: a miss, never an error.
    #[must_use]
    pub fn from_utf8(bytes: &[u8]) -> Option<Self> {
        serde_json::from_slice(bytes).ok()
    }
}

fn drop_missing(folder: &mut Folder, count: usize) {
    for p in &mut folder.playlists {
        p.tracks.retain(|&i| i < count);
    }
    for f in &mut folder.folders {
        drop_missing(f, count);
    }
}
