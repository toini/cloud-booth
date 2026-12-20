//! `PlaylistEntry` and `PlaylistEntries`: every playlist's entries straight from
//! the NML, one per ENTRY.
//!
//! The parser's `Playlist.Tracks` keeps only the entries whose key it finds in its
//! own track map and drops the rest without a trace. Its map leaves out every
//! path containing "silent" (exactly how Traktor users make separator tracks: a
//! few seconds of silence titled "==== Part 2"), every track without a file
//! (streaming), and it strips only the "Macintosh HD" volume, so a track on any
//! other volume never matches. On a real Traktor 4 collection all 699 of the 9282
//! playlist entries it dropped were separators. This keeps all of them.

use std::collections::HashMap;

use indexmap::IndexMap;
use unicode_normalization::UnicodeNormalization;

use crate::nml::xml::Element;
use crate::nml::{Track, normalize_path};
use crate::text::{eq_ignore_case, is_null_or_white_space, lower_invariant};

/// What a Traktor playlist ENTRY turned out to be. Stored in the collection
/// snapshot as its number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryKind {
    /// A collection track. Playable when Drive has the file.
    Track,
    /// A "==== Next part" placeholder, used to divide a set. Never played.
    Separator,
    /// A Beatport/Beatsource streaming track: no file anywhere to play.
    Streaming,
    /// The key matches nothing in this collection.nml.
    NotInCollection,
}

impl EntryKind {
    pub(crate) fn number(self) -> u8 {
        match self {
            Self::Track => 0,
            Self::Separator => 1,
            Self::Streaming => 2,
            Self::NotInCollection => 3,
        }
    }

    pub(crate) fn from_number(n: u8) -> Option<Self> {
        Some(match n {
            0 => Self::Track,
            1 => Self::Separator,
            2 => Self::Streaming,
            3 => Self::NotInCollection,
            _ => return None,
        })
    }
}

/// One ENTRY under a playlist's PLAYLIST node, in Traktor's order.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistEntry {
    /// 1-based, exactly Traktor's own numbering.
    pub position: i32,
    /// PRIMARYKEY KEY as Traktor wrote it.
    pub key: String,
    pub kind: EntryKind,
    /// Index into [`crate::nml::Collection::tracks`].
    pub track: Option<usize>,
    /// What to call the row when there is no track title.
    pub title: String,
}

const RULE_CHARS: [char; 5] = ['=', '-', '_', '#', '*'];

fn is_rule(c: char) -> bool {
    RULE_CHARS.contains(&c)
}

/// Separator text: a run of 3+ of `= - _ # *`, alone or leading the title
/// ("====", "==== Nyt alkaa meno", "--- warmup ---").
#[must_use]
pub fn is_separator_text(text: Option<&str>) -> bool {
    let Some(text) = text else { return false };
    !is_null_or_white_space(Some(text))
        && has_rule_run(text)
        && (separator_only(text) || separator_lead(text))
}

// Both patterns need three rule characters in a row. Checked by hand first:
// this runs three times for each of ~9,000 playlist entries on every load.
fn has_rule_run(text: &str) -> bool {
    let mut run = 0;
    for c in text.chars() {
        run = if is_rule(c) { run + 1 } else { 0 };
        if run >= 3 {
            return true;
        }
    }
    false
}

// ^[\s=\-_#*]*[=\-_#*]{3,}[\s=\-_#*]*$, given a run of three exists.
fn separator_only(text: &str) -> bool {
    text.chars().all(|c| c.is_whitespace() || is_rule(c))
}

// ^\s*[=\-_#*]{3,}(\s|$)
fn separator_lead(text: &str) -> bool {
    let rest = text.trim_start_matches(char::is_whitespace);
    let run = rest.chars().take_while(|c| is_rule(*c)).count();
    run >= 3 && rest.chars().nth(run).is_none_or(char::is_whitespace)
}

/// The words of a separator, without its rule characters: "==== Part 2" is "Part 2".
#[must_use]
pub fn separator_label(title: Option<&str>) -> String {
    title
        .unwrap_or("")
        .trim()
        .trim_matches(|c| is_rule(c) || c == ' ' || c == '\t')
        .to_owned()
}

/// Every playlist's entries, keyed by PLAYLIST UUID. `tracks` holds the parser's
/// collection tracks on entry, reused so a row and the rest of the app share one
/// track; an entry the parser left out is parsed here and appended.
pub(crate) fn read(
    root: &Element,
    tracks: &mut Vec<Track>,
) -> IndexMap<String, Vec<PlaylistEntry>> {
    let mut parsed_by_path: HashMap<String, usize> = HashMap::new();
    for (i, t) in tracks.iter().enumerate() {
        parsed_by_path.entry(t.path.clone()).or_insert(i);
    }

    let mut exact: HashMap<String, usize> = HashMap::new();
    let mut loose_source: Vec<(String, usize)> = Vec::new();

    let collection = root.element("COLLECTION");
    for entry in collection.into_iter().flat_map(|c| c.elements("ENTRY")) {
        let location = entry.element("LOCATION");
        let attr = |name: &str| location.and_then(|l| l.attr(name));
        let dir = attr("DIR").unwrap_or("");
        let file = attr("FILE").unwrap_or("");
        let volume = attr("VOLUME").unwrap_or("");
        let web = attr("WEBADDRESS");

        // The parser already read nearly every entry: find its track by the path
        // it computes instead of parsing each ENTRY a second time.
        let path = if location.is_none() {
            String::new()
        } else {
            normalize_path(&format!("{dir}{file}"))
        };
        let track = if let Some(&i) = parsed_by_path.get(&path) {
            i
        } else {
            // An entry the parser cannot read (e.g. a cue without HOTCUE) is skipped.
            let Ok(t) = Track::from_xml(entry) else {
                continue;
            };
            tracks.push(t);
            tracks.len() - 1
        };

        if !file.is_empty() {
            // Traktor's PRIMARYKEY is VOLUME + DIR + FILE, verbatim.
            exact.entry(format!("{volume}{dir}{file}")).or_insert(track);
            loose_source.push((format!("{dir}{file}"), track));
        }
        if let Some(web) = web.filter(|w| !w.is_empty()) {
            exact.entry(web.to_owned()).or_insert(track);
        }
    }

    // Built only when an exact key misses.
    let mut loose: Option<HashMap<String, usize>> = None;
    let mut loose_lookup = |dir_and_file: &str| -> Option<usize> {
        let map = loose.get_or_insert_with(|| {
            let mut m = HashMap::new();
            for (d, t) in &loose_source {
                m.entry(loose_key(d)).or_insert(*t);
            }
            m
        });
        map.get(&loose_key(dir_and_file)).copied()
    };

    let mut result: IndexMap<String, Vec<PlaylistEntry>> = IndexMap::new();

    // Only the PLAYLISTS subtree: the whole document is mostly COLLECTION entries.
    let mut lists = Vec::new();
    match root.element("PLAYLISTS") {
        Some(p) => p.descendants("PLAYLIST", &mut lists),
        None => {
            if root.name == "PLAYLIST" {
                lists.push(root);
            }
            root.descendants("PLAYLIST", &mut lists);
        }
    }
    for list in lists {
        let Some(uuid) = list.attr("UUID").filter(|u| !u.is_empty()) else {
            continue;
        };

        let mut entries = Vec::new();
        for (position, e) in (1..).zip(list.elements("ENTRY")) {
            let primary = e.element("PRIMARYKEY");
            let key = primary.and_then(|p| p.attr("KEY")).unwrap_or("");
            let kind = primary.and_then(|p| p.attr("TYPE")).unwrap_or("");

            let track = if key.is_empty() {
                None
            } else {
                exact
                    .get(key)
                    .copied()
                    .or_else(|| loose_lookup(volume_less(key)))
            };

            entries.push(classify(position, key, kind, track, tracks));
        }

        result.entry(uuid.to_owned()).or_insert(entries);
    }

    result
}

fn classify(
    position: i32,
    key: &str,
    kind: &str,
    track: Option<usize>,
    tracks: &[Track],
) -> PlaylistEntry {
    let t = track.and_then(|i| tracks.get(i));
    let file_stem = file_stem(key);
    let title = t
        .and_then(|t| t.title.as_deref())
        .filter(|s| !s.is_empty())
        .unwrap_or(&file_stem)
        .to_owned();
    let entry = |kind, track, title| PlaylistEntry {
        position,
        key: key.to_owned(),
        kind,
        track,
        title,
    };

    if is_separator_text(t.and_then(|t| t.title.as_deref()))
        || is_separator_text(t.and_then(|t| t.artist.as_deref()))
        || is_separator_text(Some(&file_stem))
    {
        return entry(EntryKind::Separator, track, title);
    }

    let streaming = is_streaming_key(key)
        || !eq_ignore_case(kind, "TRACK")
        || t.is_some_and(|t| t.path.is_empty());
    if streaming {
        let title = t
            .and_then(|t| t.title.clone())
            .unwrap_or_else(|| key.to_owned());
        return entry(EntryKind::Streaming, track, title);
    }

    match track {
        None => entry(EntryKind::NotInCollection, None, title),
        Some(_) => entry(EntryKind::Track, track, title),
    }
}

fn is_streaming_key(key: &str) -> bool {
    key.contains("://")
}

/// "Macintosh HD/:Music/:x.mp3" is "/:Music/:x.mp3". The volume name is the part
/// that differs between machines (and is "C:" on Windows).
fn volume_less(key: &str) -> &str {
    key.find("/:").map_or(key, |i| &key[i..])
}

/// macOS hands out NFD file names and most other sources NFC, and a renamed
/// folder can differ only in case; neither makes it a different file.
fn loose_key(dir_and_file: &str) -> String {
    lower_invariant(&dir_and_file.replace("/:", "/").nfc().collect::<String>())
}

/// `Path.GetFileNameWithoutExtension` of the part after the last "/:".
fn file_stem(key: &str) -> String {
    let name = key.rfind("/:").map_or(key, |i| &key[i + 2..]);
    let file = name.rsplit('/').next().unwrap_or(name);
    file.rfind('.').map_or(file, |i| &file[..i]).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separator_text() {
        for (text, expected) in [
            (Some("===="), true),
            (Some("==== Nyt alkaa meno"), true),
            (Some("--- warmup ---"), true),
            (Some("=============="), true),
            (Some("  ***  "), true),
            (Some("==Part"), false),
            (Some("Part ===="), false),
            (Some("====Part"), false),
            (Some("a---b"), false),
            (Some("   "), false),
            (None, false),
        ] {
            assert_eq!(is_separator_text(text), expected, "{text:?}");
        }
    }

    #[test]
    fn separator_label_drops_the_rule() {
        assert_eq!(separator_label(Some("==== Part 2")), "Part 2");
        assert_eq!(separator_label(Some("--- warmup ---")), "warmup");
        assert_eq!(separator_label(None), "");
    }

    #[test]
    fn keys() {
        assert_eq!(volume_less("Macintosh HD/:Music/:x.mp3"), "/:Music/:x.mp3");
        assert_eq!(volume_less("beatport://tracks/1"), "beatport://tracks/1");
        assert_eq!(
            file_stem("Macintosh HD/:Music/:Gig/:gig-one.mp3"),
            "gig-one"
        );
        assert_eq!(file_stem("beatport://tracks/16477657"), "16477657");
        assert_eq!(file_stem("x/:.hidden"), "");
        assert_eq!(
            loose_key("/:Music/:Gig/:Cafe\u{301} Noir.wav"),
            loose_key("/:MUSIC/:Gig/:Café Noir.wav")
        );
    }

    #[test]
    fn kind_numbers_round_trip() {
        for k in [
            EntryKind::Track,
            EntryKind::Separator,
            EntryKind::Streaming,
            EntryKind::NotInCollection,
        ] {
            assert_eq!(EntryKind::from_number(k.number()), Some(k));
        }
        assert_eq!(EntryKind::from_number(9), None);
    }
}
