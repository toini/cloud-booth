//! `SetMatcher`: links a recording to the playlists built for the same set. The
//! heuristic gets most of them; the user's explicit choice always wins and is
//! remembered (by the caller, under [`override_storage_key`]), because about 1
//! in 5 is ambiguous or has no playlist.

use indexmap::IndexMap;

use crate::models::set_name;
use crate::nml::{Collection, Playlist};
use crate::text::{cmp_ignore_case, utf16_len};

const STORAGE_PREFIX: &str = "set-match:";

/// The playlist that only lists recordings; never a candidate.
const RECORDED_SETS: &str = "Recorded sets";

/// The `localStorage` key of the user's pick for a recording.
#[must_use]
pub fn override_storage_key(recording_file_id: &str) -> String {
    format!("{STORAGE_PREFIX}{recording_file_id}")
}

pub struct SetMatcher<'a> {
    collection: &'a Collection,
    families: IndexMap<String, Vec<&'a Playlist>>,
}

impl<'a> SetMatcher<'a> {
    #[must_use]
    pub fn new(collection: &'a Collection) -> Self {
        let mut families: IndexMap<String, Vec<&'a Playlist>> = IndexMap::new();
        for p in collection
            .all_playlists()
            .filter(|p| p.name != RECORDED_SETS)
        {
            families.entry(set_name::key(&p.name)).or_default().push(p);
        }
        families.retain(|k, _| !k.is_empty());
        // .rec first, then shortest name: the base set before its variants.
        for family in families.values_mut() {
            family.sort_by_key(|p| (!set_name::is_recorded(&p.name), utf16_len(&p.name)));
        }
        Self {
            collection,
            families,
        }
    }

    /// Playlists plausibly belonging to the same set as this recording, best first.
    ///
    /// `recording_year` is the year the set was played. A code like "C4" gets
    /// reused across years, so "C4 2026-08-16.wav" matches both "C4 2025 Dark Tek
    /// Chillout" and its 2026 successor on prefix alone; the year separates them.
    #[must_use]
    pub fn candidates(
        &self,
        recording_file_name: &str,
        recording_year: Option<i32>,
    ) -> Vec<&'a Playlist> {
        let key = set_name::key(recording_file_name);
        if key.is_empty() {
            return Vec::new();
        }

        if let Some(exact) = self.families.get(&key) {
            return rank(exact.clone(), recording_year);
        }

        // Fall back to a shared prefix, closest first: "H15" finding "H15 2023 Darker Sounds".
        let mut prefixed: Vec<(&String, &Vec<&'a Playlist>)> = self
            .families
            .iter()
            .filter(|(k, _)| k.starts_with(&key) || key.starts_with(k.as_str()))
            .collect();
        prefixed.sort_by_key(|(k, _)| utf16_len(k).abs_diff(utf16_len(&key)));
        rank(
            prefixed
                .into_iter()
                .flat_map(|(_, v)| v.iter().copied())
                .collect(),
            recording_year,
        )
    }

    /// The playlist to show: the user's pick (`picked_uuid`, from storage) when it
    /// still exists, else the best guess.
    #[must_use]
    pub fn resolve(
        &self,
        recording_file_name: &str,
        picked_uuid: Option<&str>,
        recording_year: Option<i32>,
    ) -> Option<&'a Playlist> {
        let candidates = self.candidates(recording_file_name, recording_year);
        if let Some(pinned) =
            picked_uuid.and_then(|uuid| self.collection.all_playlists().find(|p| p.uuid == uuid))
        {
            return Some(pinned);
        }
        candidates.into_iter().next()
    }

    /// Every playlist, for the "none of these" case where the user picks manually.
    ///
    /// .NET sorts these with the browser culture's string comparison, which Rust
    /// has no equivalent of. This sorts case-insensitively, then ordinally.
    #[must_use]
    pub fn all_playlists(&self) -> Vec<&'a Playlist> {
        let mut all: Vec<&'a Playlist> = self
            .collection
            .all_playlists()
            .filter(|p| p.name != RECORDED_SETS)
            .collect();
        all.sort_by(|a, b| cmp_ignore_case(&a.name, &b.name).then_with(|| a.name.cmp(&b.name)));
        all
    }
}

fn rank(mut playlists: Vec<&Playlist>, year: Option<i32>) -> Vec<&Playlist> {
    let year = year.map(|y| y.to_string());
    playlists.sort_by_key(|p| {
        let has_year = year.as_deref().is_some_and(|y| p.name.contains(y));
        (
            !has_year,
            !set_name::is_recorded(&p.name),
            utf16_len(&p.name),
        )
    });
    playlists
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nml::fixture_collection;

    fn names(playlists: &[&Playlist]) -> Vec<String> {
        playlists.iter().map(|p| p.name.clone()).collect()
    }

    #[test]
    fn a_recording_with_a_trailing_date_finds_its_family_rec_first() {
        let c = fixture_collection();
        let m = SetMatcher::new(&c);
        assert_eq!(
            names(&m.candidates("Z11-3 2021-09-17.mp3", Some(2021))),
            ["Z11-3.rec", "Z11-3"]
        );
    }

    #[test]
    fn the_year_separates_a_reused_code() {
        let c = fixture_collection();
        let m = SetMatcher::new(&c);
        let found = m.candidates("C4 2026-08-16.wav", Some(2026));
        assert_eq!(
            names(&found),
            ["C4 2026 Dark Tek Chillout", "C4 2025 Dark Tek Chillout"]
        );
        assert_eq!(
            m.resolve("C4 2026-08-16.wav", None, Some(2026))
                .map(|p| p.name.as_str()),
            Some("C4 2026 Dark Tek Chillout")
        );
    }

    #[test]
    fn a_pick_wins_and_a_vanished_pick_falls_back() {
        let c = fixture_collection();
        let m = SetMatcher::new(&c);
        let picked = m.resolve(
            "Z11-3 2021-09-17.mp3",
            Some("0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5c"),
            None,
        );
        assert_eq!(picked.map(|p| p.name.as_str()), Some("Old Sets"));
        let gone = m.resolve("Z11-3 2021-09-17.mp3", Some("nope"), None);
        assert_eq!(gone.map(|p| p.name.as_str()), Some("Z11-3.rec"));
        assert!(m.candidates("", None).is_empty());
        assert_eq!(override_storage_key("abc"), "set-match:abc");
    }

    #[test]
    fn all_playlists_leaves_out_recorded_sets() {
        let c = fixture_collection();
        let all = SetMatcher::new(&c).all_playlists();
        assert!(all.iter().all(|p| p.name != "Recorded sets"));
        assert_eq!(
            all.first().map(|p| p.name.as_str()),
            Some("C4 2025 Dark Tek Chillout")
        );
    }
}
