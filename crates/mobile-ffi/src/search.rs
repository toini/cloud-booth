//! The car's search: the shared index ([`tgd_core::search`]) over the tracks the device can play.
//!
//! The media library holds only what the browse tree shows, so what a search looks at (every playable track, with its
//! label, comments, stars…) is kept apart, in a file of its own. A start reads the library alone; this is read, and
//! the index built, with the first search.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use tgd_core::nml::{Collection, TRAKTOR_ROOT_NODE_NAME};
use tgd_core::search::{Index, PlaylistDoc, PlaylistHit, SpokenRequest, TrackDoc};

use crate::drive::DriveIndex;
use crate::library::{MediaTrack, media_track};

/// What the index looks at besides what the car shows.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SearchTrack {
    track: MediaTrack,
    /// The track's own title is missing: `track.title` is its file's name.
    untitled: bool,
    label: String,
    comment: String,
    comment2: String,
    file_name: String,
    stars: u8,
    added_year: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SearchPlaylist {
    uuid: String,
    name: String,
    folder: String,
    /// Places in [`Stored::tracks`].
    tracks: Vec<usize>,
    /// Its rows with a Drive file, as the browse tree counts them.
    playable: u32,
}

/// Bump when the stored shape, or what [`LibrarySearch::build`] derives, changes: an older file is then a miss.
const STORED_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct Stored {
    v: u32,
    tracks: Vec<SearchTrack>,
    playlists: Vec<SearchPlaylist>,
}

/// A playlist that was found. Its uuid is the browse tree's.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FoundPlaylist {
    pub uuid: String,
    pub name: String,
    pub playable: u32,
    /// Found by its name or folder, not only by the tracks in it.
    pub by_name: bool,
}

/// Best first, as the search box shows them.
#[derive(Debug, Clone, Default, PartialEq, uniffi::Record)]
pub struct Found {
    pub playlists: Vec<FoundPlaylist>,
    pub tracks: Vec<MediaTrack>,
}

/// What a voice assistant heard; empty text where it did not say.
#[derive(Debug, Clone, Default, uniffi::Record)]
pub struct SpokenSearch {
    pub phrase: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub playlist: String,
}

/// What to play for a [`SpokenSearch`].
#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum SpokenAnswer {
    /// It names nothing in particular: "play some music".
    Anything,
    Playlist {
        uuid: String,
    },
    /// Empty when nothing matches.
    Tracks {
        tracks: Vec<MediaTrack>,
    },
}

#[derive(Debug, uniffi::Object)]
pub struct LibrarySearch {
    stored: Stored,
    index: OnceLock<Index>,
}

impl LibrarySearch {
    pub(crate) fn build(collection: &Collection, drive: &DriveIndex) -> Self {
        let mut place_of: HashMap<usize, usize> = HashMap::new();
        let mut tracks = Vec::new();
        for (id, t) in collection.collection_tracks().iter().enumerate() {
            let (Some(doc), Some(track)) = (
                TrackDoc::of(collection, id, t),
                media_track(collection, t, drive),
            ) else {
                continue;
            };
            place_of.insert(id, tracks.len());
            tracks.push(SearchTrack {
                untitled: doc.title.trim().is_empty(),
                label: doc.label.to_owned(),
                comment: doc.comment.to_owned(),
                comment2: doc.comment2.to_owned(),
                file_name: doc.file_name.to_owned(),
                stars: doc.stars,
                added_year: doc.added_year,
                track,
            });
        }
        let playlists = collection
            .folders
            .iter()
            .flat_map(|f| f.playlists.iter().map(move |p| (f, p)))
            .map(|(f, p)| {
                let playable = p
                    .tracks
                    .iter()
                    .filter(|&&t| {
                        collection
                            .track(t)
                            .is_some_and(|t| drive.resolve(&t.path).is_some())
                    })
                    .count();
                SearchPlaylist {
                    uuid: p.uuid.clone(),
                    name: p.name.clone(),
                    folder: f
                        .name
                        .clone()
                        .filter(|n| n != TRAKTOR_ROOT_NODE_NAME)
                        .unwrap_or_default(),
                    tracks: p
                        .tracks
                        .iter()
                        .filter_map(|t| place_of.get(t).copied())
                        .collect(),
                    playable: u32::try_from(playable).unwrap_or(u32::MAX),
                }
            })
            .collect();
        Self::over(Stored {
            v: STORED_VERSION,
            tracks,
            playlists,
        })
    }

    fn over(stored: Stored) -> Self {
        Self {
            stored,
            index: OnceLock::new(),
        }
    }

    fn index(&self) -> &Index {
        self.index.get_or_init(|| {
            let tracks = self
                .stored
                .tracks
                .iter()
                .enumerate()
                .map(|(id, s)| TrackDoc {
                    id,
                    title: if s.untitled { "" } else { &s.track.title },
                    artist: s.track.artist.as_deref().unwrap_or(""),
                    album: s.track.album.as_deref().unwrap_or(""),
                    genre: s.track.genre.as_deref().unwrap_or(""),
                    label: &s.label,
                    comment: &s.comment,
                    comment2: &s.comment2,
                    key: s.track.musical_key.as_deref().unwrap_or(""),
                    file_name: &s.file_name,
                    bpm: s.track.bpm,
                    stars: s.stars,
                    added_year: s.added_year,
                });
            let playlists = self
                .stored
                .playlists
                .iter()
                .enumerate()
                .map(|(id, p)| PlaylistDoc {
                    id,
                    name: &p.name,
                    folder: &p.folder,
                    tracks: p.tracks.clone(),
                });
            Index::new(tracks, playlists)
        })
    }

    /// Each Drive file once: two collection entries can name the same one.
    fn tracks(&self, ids: &[usize], most: u32) -> Vec<MediaTrack> {
        let mut seen = HashSet::new();
        ids.iter()
            .filter_map(|&id| self.stored.tracks.get(id))
            .filter(|s| seen.insert(s.track.file_id.as_str()))
            .take(most as usize)
            .map(|s| s.track.clone())
            .collect()
    }

    fn playlist(&self, hit: PlaylistHit) -> Option<FoundPlaylist> {
        self.stored.playlists.get(hit.id).map(|p| FoundPlaylist {
            uuid: p.uuid.clone(),
            name: p.name.clone(),
            playable: p.playable,
            by_name: hit.by_name,
        })
    }
}

#[uniffi::export]
impl LibrarySearch {
    /// Builds the index, if no search has yet, and says how many tracks it holds.
    pub fn prepare(&self) -> u32 {
        self.index();
        u32::try_from(self.stored.tracks.len()).unwrap_or(u32::MAX)
    }

    /// What the search box finds for `query`, of what the car can play; the car's keyboard takes dictation. At most `most_tracks` tracks.
    pub fn find(&self, query: &str, most_tracks: u32) -> Found {
        let results = self.index().search_dictated(query);
        Found {
            tracks: self.tracks(&results.tracks, most_tracks),
            playlists: results
                .playlists
                .into_iter()
                .filter_map(|hit| self.playlist(hit))
                .collect(),
        }
    }

    /// What a voice request plays. At most `most_tracks` tracks.
    #[allow(clippy::needless_pass_by_value)] // UniFFI records come by value.
    pub fn spoken(&self, request: SpokenSearch, most_tracks: u32) -> SpokenAnswer {
        let Some(spoken) = self.index().spoken(&SpokenRequest {
            phrase: &request.phrase,
            title: &request.title,
            artist: &request.artist,
            album: &request.album,
            playlist: &request.playlist,
        }) else {
            return SpokenAnswer::Anything;
        };
        let playlist = spoken
            .playlist
            .and_then(|id| self.stored.playlists.get(id))
            .filter(|p| p.playable > 0);
        match playlist {
            Some(p) => SpokenAnswer::Playlist {
                uuid: p.uuid.clone(),
            },
            None => SpokenAnswer::Tracks {
                tracks: self.tracks(&spoken.tracks, most_tracks),
            },
        }
    }

    /// A playable track by its Drive file, also one that is in no playlist.
    pub fn track(&self, file_id: &str) -> Option<MediaTrack> {
        self.stored
            .tracks
            .iter()
            .find(|s| s.track.file_id == file_id)
            .map(|s| s.track.clone())
    }

    /// As bytes, for the device's own copy; `None` if it cannot be written.
    pub fn encode(&self) -> Option<Vec<u8>> {
        serde_json::to_vec(&self.stored).ok()
    }
}

/// What [`LibrarySearch::encode`] wrote; `None` when it is unreadable or from another version of the app.
#[uniffi::export]
#[must_use]
#[allow(clippy::needless_pass_by_value)] // By value is a ByteArray in Kotlin; a slice is a ByteBuffer.
pub fn decode_search(bytes: Vec<u8>) -> Option<Arc<LibrarySearch>> {
    serde_json::from_slice::<Stored>(&bytes)
        .ok()
        .filter(|s| s.v == STORED_VERSION)
        .map(|s| Arc::new(LibrarySearch::over(s)))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::library::tests::{FIXTURE, fixture_index};

    fn stored_and_read() -> LibrarySearch {
        let built = LibrarySearch::build(&Collection::parse(FIXTURE).unwrap(), &fixture_index());
        Arc::into_inner(decode_search(built.encode().unwrap()).unwrap()).unwrap()
    }

    /// The same as the search box over the whole collection, less the tracks Drive has no file for.
    #[test]
    fn finds_what_the_search_box_finds_in_the_same_order() {
        let collection = Collection::parse(FIXTURE).unwrap();
        let (drive, shared) = (fixture_index(), Index::of_collection(&collection));
        let car = stored_and_read();
        let playlists: Vec<_> = collection.all_playlists().collect();
        let mut found = 0;
        for query in [
            "alpha",
            "drift alpha",
            "fixture album",
            "psytech",
            "psytech bpm:<130",
            "bpm:100-150",
            "rating:1+",
            "added:2024",
            "café noir",
            "gig",
            "gig night",
            "gig oen",
            "label:a",
            "key:8a",
            "a",
            "====",
            "",
        ] {
            let expected = shared.search(query);
            let mut seen = HashSet::new();
            let tracks: Vec<MediaTrack> = expected
                .tracks
                .iter()
                .filter_map(|&id| media_track(&collection, collection.track(id)?, &drive))
                .filter(|t| seen.insert(t.file_id.clone()))
                .collect();
            found += tracks.len();
            let actual = car.find(query, u32::MAX);
            assert_eq!(actual.tracks, tracks, "{query}");
            let by_name = |hits: Vec<(String, bool)>| -> Vec<String> {
                // Sorted: a tie between names goes by how many matching tracks they hold, and the car counts playable ones.
                let mut names: Vec<_> = hits.into_iter().filter(|h| h.1).map(|h| h.0).collect();
                names.sort_unstable();
                names
            };
            assert_eq!(
                by_name(
                    actual
                        .playlists
                        .into_iter()
                        .map(|p| (p.uuid, p.by_name))
                        .collect()
                ),
                by_name(
                    expected
                        .playlists
                        .iter()
                        .map(|p| (playlists[p.id].uuid.clone(), p.by_name))
                        .collect()
                ),
                "{query}"
            );
        }
        assert!(found > 20, "the queries find something: {found}");
    }

    #[test]
    fn a_track_in_no_playlist_is_found_and_named_by_its_file() {
        let car = stored_and_read();
        let set = car.find("z11-3", 10).tracks.remove(0);
        assert_eq!(set.file_id, "drive-z11-3");
        assert_eq!(car.track("drive-z11-3"), Some(set));
        assert_eq!(car.track("nothing"), None);
        assert_eq!(car.find("a", 2).tracks.len(), 2);
    }

    #[test]
    fn a_spoken_playlist_is_the_browse_trees() {
        let car = stored_and_read();
        let library = crate::library::build(
            &Collection::parse(FIXTURE).unwrap(),
            &fixture_index(),
            "nml",
        );
        let gig = library
            .folders
            .iter()
            .flat_map(|f| &f.playlists)
            .chain(&library.root_playlists)
            .find(|p| p.name == "Gig Night")
            .unwrap();
        let ask = |phrase: &str| {
            car.spoken(
                SpokenSearch {
                    phrase: phrase.to_owned(),
                    ..SpokenSearch::default()
                },
                50,
            )
        };
        assert_eq!(
            ask("play my gig night playlist"),
            SpokenAnswer::Playlist {
                uuid: gig.uuid.clone()
            }
        );
        assert_eq!(ask("play some music"), SpokenAnswer::Anything);
        assert_eq!(ask("zzzzzzzz"), SpokenAnswer::Tracks { tracks: vec![] });
        let SpokenAnswer::Tracks { tracks } = ask("alpha drift") else {
            panic!("tracks");
        };
        assert_eq!(tracks[0].title, "Alpha Drift");
    }

    #[test]
    fn another_version_or_a_broken_file_is_a_miss() {
        assert!(decode_search(b"{\"v\":0,\"tracks\":[],\"playlists\":[]}".to_vec()).is_none());
        assert!(decode_search(b"{\"v\":1,\"tra".to_vec()).is_none());
    }
}
