//! Search over the collection: tracks and playlists by name or metadata, as the user types.
//!
//! A query is words, in any order, that must all match, plus optional filters: `bpm:120-128`, `key:8A`,
//! `rating:4+`, `added:2024`, and `field:words` for one field (`label:"some label"`). Case and accents don't
//! count. A word matches a whole word, the start of one, or (from three letters) any part of one, best first.
//! Typos are only tried when a word, or the whole query, finds nothing, so they never dilute real matches.
//!
//! [`Index`] is built from neutral records ([`TrackDoc`], [`PlaylistDoc`]), so another source than the NML can
//! feed it. The ids it answers with are the caller's.

use std::cmp::Reverse;
use std::collections::HashMap;

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::models::playlist_entry::is_separator_text;
use crate::models::track_date;
use crate::nml::{Collection, TRAKTOR_ROOT_NODE_NAME, Track};

/// One track to index. Empty text means the track has none.
#[derive(Debug, Clone, Copy, Default)]
pub struct TrackDoc<'a> {
    pub id: usize,
    pub title: &'a str,
    pub artist: &'a str,
    pub album: &'a str,
    pub genre: &'a str,
    pub label: &'a str,
    pub comment: &'a str,
    /// Traktor's "Comment 2".
    pub comment2: &'a str,
    /// As written: Camelot ("8A"), Open Key ("1m") or musical ("Am").
    pub key: &'a str,
    pub file_name: &'a str,
    pub bpm: Option<f32>,
    /// 0 is unrated.
    pub stars: u8,
    pub added_year: Option<i32>,
}

impl<'a> TrackDoc<'a> {
    /// A track of the collection; `None` for a separator, which is not music.
    #[must_use]
    pub fn of(c: &'a Collection, id: usize, t: &'a Track) -> Option<Self> {
        if is_separator_text(t.title.as_deref()) || is_separator_text(t.artist.as_deref()) {
            return None;
        }
        Some(Self {
            id,
            title: t.title.as_deref().unwrap_or(""),
            artist: t.artist.as_deref().unwrap_or(""),
            album: c.album_of(Some(t)).unwrap_or(""),
            genre: t.genre.as_deref().unwrap_or(""),
            label: t.label.as_deref().unwrap_or(""),
            comment: t.comment.as_deref().unwrap_or(""),
            comment2: t.rating.as_deref().unwrap_or(""),
            key: t.key.as_deref().unwrap_or(""),
            file_name: file_stem(&t.path),
            bpm: t.bpm,
            stars: stars_of(c.ranking_of(Some(t))),
            added_year: track_date::parse(t.import_date.as_deref())
                .map(|d| chrono::Datelike::year(&d)),
        })
    }
}

/// One playlist to index.
#[derive(Debug, Clone, Default)]
pub struct PlaylistDoc<'a> {
    pub id: usize,
    pub name: &'a str,
    pub folder: &'a str,
    /// [`TrackDoc::id`]s, in any order; ids that were not indexed are ignored.
    pub tracks: Vec<usize>,
}

/// A playlist found by its own name, or because of what is in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaylistHit {
    pub id: usize,
    /// Its name or folder matches the whole query.
    pub by_name: bool,
    /// How many of its tracks match.
    pub matching_tracks: usize,
}

/// Best first. Not cut: the caller shows as many as fit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Results {
    pub tracks: Vec<usize>,
    /// Found by name first, then by how many of their tracks match.
    pub playlists: Vec<PlaylistHit>,
    /// A word had no match as typed: these are near spellings.
    pub approximate: bool,
}

impl Results {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty() && self.playlists.is_empty()
    }
}

/// A request to play something, as a voice assistant hears it. Empty text means it did not say.
#[derive(Debug, Clone, Copy, Default)]
pub struct SpokenRequest<'a> {
    /// All of it: "midnight ferry by lumen", "my warm-up playlist".
    pub phrase: &'a str,
    pub title: &'a str,
    pub artist: &'a str,
    pub album: &'a str,
    pub playlist: &'a str,
}

/// What a [`SpokenRequest`] plays.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Spoken {
    /// Play this playlist rather than the tracks.
    pub playlist: Option<usize>,
    /// Best first.
    pub tracks: Vec<usize>,
}

/// Words people say around a name. Only left out when the phrase finds nothing with them: they are in titles too.
const SPOKEN_AROUND: [&str; 25] = [
    "a",
    "album",
    "an",
    "and",
    "artist",
    "at",
    "by",
    "called",
    "from",
    "in",
    "me",
    "music",
    "my",
    "on",
    "play",
    "playlist",
    "playlists",
    "please",
    "some",
    "song",
    "songs",
    "the",
    "track",
    "tracks",
    "with",
];

/* ---------- text ---------- */

/// Lower case without accents: "Säkkijärvi" is "sakkijarvi", "Røyksopp" is "royksopp".
fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.nfkd().filter(|c| !is_combining_mark(*c)) {
        for c in c.to_lowercase() {
            match c {
                // Letters Unicode does not decompose.
                'ø' => out.push('o'),
                'ł' => out.push('l'),
                'đ' | 'ð' => out.push('d'),
                'ħ' => out.push('h'),
                'ı' => out.push('i'),
                'æ' => out.push_str("ae"),
                'œ' => out.push_str("oe"),
                'ß' => out.push_str("ss"),
                'þ' => out.push_str("th"),
                // "Don't" is one word, also when typed "dont".
                '\'' | '’' | '‘' | '`' => {}
                // What lower-casing "İ" leaves behind.
                c if is_combining_mark(c) => {}
                c => out.push(c),
            }
        }
    }
    out
}

fn words(folded: &str) -> impl Iterator<Item = &str> {
    folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
}

/// The words of `text`, folded, with one space between: what a whole title is compared as.
fn joined(text: &str) -> String {
    words(&fold(text)).collect::<Vec<_>>().join(" ")
}

/* ---------- fields ---------- */

type Fields = u16;

const TITLE: Fields = 1;
const ARTIST: Fields = 1 << 1;
const ALBUM: Fields = 1 << 2;
const LABEL: Fields = 1 << 3;
const GENRE: Fields = 1 << 4;
const COMMENT: Fields = 1 << 5;
const COMMENT2: Fields = 1 << 6;
const KEY: Fields = 1 << 7;
const FILE: Fields = 1 << 8;
/// Of a playlist, whose words are indexed apart from the tracks'.
const NAME: Fields = 1;
const FOLDER: Fields = 1 << 1;
const ANY: Fields = Fields::MAX;

fn track_weight(field: Fields) -> u32 {
    match field {
        TITLE => 10,
        ARTIST => 9,
        ALBUM | LABEL => 5,
        GENRE | KEY => 4,
        COMMENT | COMMENT2 => 3,
        _ => 2,
    }
}

fn playlist_weight(field: Fields) -> u32 {
    if field == NAME { 10 } else { 4 }
}

/* ---------- keys ---------- */

/// A musical key as one of 24 numbers, whichever way it is written. `None` when it is not a whole key.
fn parse_key(text: &str) -> Option<u8> {
    let t: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        let number: u8 = t[..digits].parse().ok().filter(|n| (1..=12).contains(n))?;
        // Camelot 8A is Open Key 1m; the wheels are seven steps apart.
        let (camelot, major) = match &t[digits..] {
            "a" => (number, 0),
            "b" => (number, 1),
            "m" => ((number + 6) % 12 + 1, 0),
            "d" => ((number + 6) % 12 + 1, 1),
            _ => return None,
        };
        return Some((camelot - 1) * 2 + major);
    }
    let mut chars = t.chars();
    let mut pitch: i32 = match chars.next()? {
        'c' => 0,
        'd' => 2,
        'e' => 4,
        'f' => 5,
        'g' => 7,
        'a' => 9,
        'b' => 11,
        _ => return None,
    };
    let mut mode = chars.as_str();
    if let Some(rest) = mode.strip_prefix(['#', '♯']) {
        (pitch, mode) = (pitch + 1, rest);
    } else if let Some(rest) = mode.strip_prefix(['b', '♭']) {
        (pitch, mode) = (pitch - 1, rest);
    }
    let major = match mode {
        "m" | "min" | "minor" => false,
        "" | "maj" | "major" => true,
        _ => return None,
    };
    // A fifth up is one step on the Camelot wheel: 1A is A flat minor, 1B is B major.
    let first = if major { 11 } else { 8 };
    let step = u8::try_from(((pitch - first) * 7).rem_euclid(12)).ok()?;
    Some(step * 2 + u8::from(major))
}

/* ---------- queries ---------- */

/// Both ends included.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Range {
    low: f64,
    high: f64,
}

impl Range {
    fn contains(self, value: f64) -> bool {
        value >= self.low && value <= self.high
    }

    /// "128", "120-128", "120-", "120+", ">120", ">=120", "<120", "<=120". `step` is the smallest difference shown:
    /// ">120" starts one step above.
    fn parse(text: &str, step: f64) -> Option<Self> {
        let number = |s: &str| {
            let s = s.trim().replace(',', ".");
            let digits = !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == '.');
            digits.then(|| s.parse::<f64>().ok()).flatten()
        };
        let from = |low| Self {
            low,
            high: f64::INFINITY,
        };
        let to = |high| Self {
            low: f64::NEG_INFINITY,
            high,
        };
        let t = text.trim();
        if let Some(n) = t.strip_prefix(">=") {
            return number(n).map(from);
        }
        if let Some(n) = t.strip_prefix('>') {
            return number(n).map(|n| from(n + step));
        }
        if let Some(n) = t.strip_prefix("<=") {
            return number(n).map(to);
        }
        if let Some(n) = t.strip_prefix('<') {
            return number(n).map(|n| to(n - step));
        }
        if let Some(n) = t.strip_suffix('+') {
            return number(n).map(from);
        }
        if let Some((a, b)) = t.split_once(['-', '–', '—']) {
            let a = number(a)?;
            if b.trim().is_empty() {
                return Some(from(a));
            }
            let b = number(b)?;
            return Some(Self {
                low: a.min(b),
                high: a.max(b),
            });
        }
        number(t).map(|n| Self { low: n, high: n })
    }
}

/// A whole number means every tempo that rounds to it: "128" also finds 127.53, which nobody calls 127.
fn parse_bpm(text: &str) -> Option<Range> {
    let range = Range::parse(text, 0.1)?;
    let single = (range.high - range.low).abs() < f64::EPSILON;
    if single && range.low.fract() == 0.0 {
        return Some(Range {
            low: range.low - 0.5,
            high: range.low + 0.4,
        });
    }
    Some(range)
}

#[derive(Debug, Clone, PartialEq)]
struct Word {
    text: String,
    fields: Fields,
    /// The key it names, when it names one: "8a" also finds a track whose key is written "Am".
    key: Option<u8>,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Query {
    words: Vec<Word>,
    bpm: Option<Range>,
    stars: Option<Range>,
    added: Option<Range>,
    key: Option<u8>,
}

/// What a filter's name stands for.
enum Filter {
    Bpm,
    Stars,
    Added,
    Key,
    Text(Fields),
}

fn filter_named(name: &str) -> Option<Filter> {
    Some(match name.to_lowercase().as_str() {
        "bpm" | "tempo" => Filter::Bpm,
        "rating" | "stars" => Filter::Stars,
        "added" => Filter::Added,
        "key" => Filter::Key,
        "title" | "track" => Filter::Text(TITLE),
        "artist" => Filter::Text(ARTIST),
        "album" | "release" => Filter::Text(ALBUM),
        "label" => Filter::Text(LABEL),
        "genre" => Filter::Text(GENRE),
        "comment" => Filter::Text(COMMENT | COMMENT2),
        "file" => Filter::Text(FILE),
        _ => return None,
    })
}

/// Splits on white space, except inside double quotes. A quote left open runs to the end: it is still being typed.
fn split_query(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut part = String::new();
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' | '“' | '”' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !part.is_empty() {
                    parts.push(std::mem::take(&mut part));
                }
            }
            c => part.push(c),
        }
    }
    if !part.is_empty() {
        parts.push(part);
    }
    parts
}

impl Query {
    fn parse(text: &str) -> Self {
        let mut query = Self::default();
        let mut parts = split_query(text).into_iter().peekable();
        while let Some(part) = parts.next() {
            if let Some((name, value)) = part.split_once(':')
                && let Some(filter) = filter_named(name)
            {
                // "label: x", as a phone's keyboard spaces it. Nothing after the colon yet: no filter yet.
                let value = if value.is_empty() {
                    parts.next().unwrap_or_default()
                } else {
                    value.to_owned()
                };
                query.add_filter(&filter, &value);
                continue;
            }
            // "128bpm", "120-128 bpm".
            let number = strip_suffix_ignore_case(&part, "bpm");
            let followed = parts.peek().is_some_and(|p| p.eq_ignore_ascii_case("bpm"));
            if let Some(range) = number
                .or_else(|| followed.then_some(part.as_str()))
                .and_then(parse_bpm)
            {
                if number.is_none() {
                    parts.next();
                }
                query.bpm = Some(range);
                continue;
            }
            query.add_words(&part, ANY);
        }
        query
    }

    fn add_filter(&mut self, filter: &Filter, value: &str) {
        match filter {
            Filter::Text(fields) => self.add_words(value, *fields),
            Filter::Key => match parse_key(value) {
                Some(key) => self.key = Some(key),
                // Half typed ("key:8"): whatever starts like it.
                None => self.add_words(value, KEY),
            },
            // A value that is no number yet (">", "4-x") filters nothing.
            Filter::Bpm => self.bpm = parse_bpm(value).or(self.bpm),
            Filter::Stars => self.stars = Range::parse(value, 1.0).or(self.stars),
            Filter::Added => self.added = Range::parse(value, 1.0).or(self.added),
        }
    }

    fn add_words(&mut self, text: &str, fields: Fields) {
        for w in words(&fold(text)) {
            // Only with a number: "am" and "b" are words.
            let numbered = w.starts_with(|c: char| c.is_ascii_digit());
            self.words.push(Word {
                text: w.to_owned(),
                fields,
                key: (numbered && fields == ANY).then(|| parse_key(w)).flatten(),
            });
        }
    }

    fn has_filters(&self) -> bool {
        self.bpm.is_some() || self.stars.is_some() || self.added.is_some() || self.key.is_some()
    }

    fn is_empty(&self) -> bool {
        self.words.is_empty() && !self.has_filters()
    }

    /// Without the words people say around a name.
    fn bare(&self) -> Self {
        let mut bare = self.clone();
        bare.words
            .retain(|w| w.fields != ANY || !SPOKEN_AROUND.contains(&w.text.as_str()));
        bare
    }

    /// The words that may be anywhere, as [`joined`] writes a title.
    fn phrase(&self) -> String {
        self.words
            .iter()
            .filter(|w| w.fields == ANY)
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn accepts(&self, facts: &Facts) -> bool {
        let within = |range: Option<Range>, value: Option<f64>| {
            range.is_none_or(|r| value.is_some_and(|v| r.contains(v)))
        };
        within(self.bpm, facts.bpm)
            && within(self.stars, Some(f64::from(facts.stars)))
            && within(self.added, facts.added)
            && self.key.is_none_or(|k| facts.key == Some(k))
    }
}

fn strip_suffix_ignore_case<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let at = text.len().checked_sub(suffix.len())?;
    let tail = text.get(at..)?;
    tail.eq_ignore_ascii_case(suffix).then(|| &text[..at])
}

/* ---------- typos ---------- */

/// How many mistakes a word of this length may have.
fn allowed_typos(len: usize) -> usize {
    match len {
        0..=3 => 0,
        4..=7 => 1,
        _ => 2,
    }
}

/// The fewest edits (a letter added, missing, wrong, or two swapped) between `typed` and `word` or a beginning of
/// it, if that is at most `max`. A beginning, because the word may still be being typed.
fn typo_distance(typed: &[char], word: &[char], max: usize) -> Option<usize> {
    let word = &word[..word.len().min(typed.len() + max)];
    if word.len() + max < typed.len() {
        return None;
    }
    let mut before: Vec<usize> = Vec::new();
    let mut previous: Vec<usize> = (0..=word.len()).collect();
    for (i, t) in typed.iter().enumerate() {
        let mut row = vec![i + 1; word.len() + 1];
        for (j, w) in word.iter().enumerate() {
            let mut best = (previous[j] + usize::from(t != w))
                .min(previous[j + 1] + 1)
                .min(row[j] + 1);
            if i > 0 && j > 0 && *t == word[j - 1] && typed[i - 1] == *w {
                best = best.min(before[j - 1] + 1);
            }
            row[j + 1] = best;
        }
        if row.iter().min().is_none_or(|m| *m > max) {
            return None;
        }
        before = std::mem::replace(&mut previous, row);
    }
    previous.into_iter().min().filter(|d| *d <= max)
}

/* ---------- the index ---------- */

/// A track's or a playlist's slot, and the field of it a word is in.
type Place = (u32, Fields);

/// Every distinct word, and where it is.
#[derive(Debug, Default)]
struct Vocabulary {
    by_word: HashMap<String, usize>,
    words: Vec<(Box<str>, Vec<Place>)>,
}

/// How good a word's match is, times the field's weight.
const WHOLE: u32 = 8;
const START: u32 = 5;
const PART: u32 = 2;
const TYPO: u32 = 1;

impl Vocabulary {
    fn add(&mut self, slot: u32, field: Fields, text: &str) {
        for w in words(&fold(text)) {
            let at = match self.by_word.get(w) {
                Some(&at) => at,
                None => {
                    self.words.push((w.into(), Vec::new()));
                    self.by_word.insert(w.to_owned(), self.words.len() - 1);
                    self.words.len() - 1
                }
            };
            let places = &mut self.words[at].1;
            if places.last() != Some(&(slot, field)) {
                places.push((slot, field));
            }
        }
    }

    /// The best score of `word` for each of `count` slots, 0 where it does not match, and whether any does.
    fn score(
        &self,
        word: &Word,
        typos: bool,
        count: usize,
        weight: fn(Fields) -> u32,
    ) -> (Vec<u32>, bool) {
        let mut scores = vec![0; count];
        let mut found = false;
        let typed: Vec<char> = word.text.chars().collect();
        let max = if typos { allowed_typos(typed.len()) } else { 0 };
        let mut letters: Vec<char> = Vec::new();
        for (candidate, places) in &self.words {
            let quality = if candidate.starts_with(&word.text) {
                if candidate.len() == word.text.len() {
                    WHOLE
                } else {
                    START
                }
            } else if typed.len() >= 3 && candidate.contains(&word.text) {
                PART
            } else if max > 0 {
                letters.clear();
                letters.extend(candidate.chars());
                if typo_distance(&typed, &letters, max).is_none() {
                    continue;
                }
                TYPO
            } else {
                continue;
            };
            for &(slot, field) in places {
                if field & word.fields != 0
                    && let Some(s) = scores.get_mut(slot as usize)
                {
                    *s = (*s).max(quality * weight(field));
                    found = true;
                }
            }
        }
        (scores, found)
    }
}

/// What the filters and the order look at.
#[derive(Debug)]
struct Facts {
    id: usize,
    /// As shown: one decimal.
    bpm: Option<f64>,
    stars: u8,
    added: Option<f64>,
    key: Option<u8>,
    title: String,
    artist: String,
}

#[derive(Debug)]
struct IndexedPlaylist {
    id: usize,
    name: String,
    /// Slots in [`Index::tracks`], each once.
    tracks: Vec<u32>,
}

#[derive(Debug, Default)]
pub struct Index {
    tracks: Vec<Facts>,
    track_words: Vocabulary,
    playlists: Vec<IndexedPlaylist>,
    playlist_words: Vocabulary,
}

impl Index {
    #[must_use]
    pub fn new<'a>(
        tracks: impl IntoIterator<Item = TrackDoc<'a>>,
        playlists: impl IntoIterator<Item = PlaylistDoc<'a>>,
    ) -> Self {
        let mut index = Self::default();
        let mut slot_of: HashMap<usize, u32> = HashMap::new();
        for (slot, t) in (0_u32..).zip(tracks) {
            slot_of.insert(t.id, slot);
            for (field, text) in [
                (TITLE, t.title),
                (ARTIST, t.artist),
                (ALBUM, t.album),
                (LABEL, t.label),
                (GENRE, t.genre),
                (COMMENT, t.comment),
                (COMMENT2, t.comment2),
                (KEY, t.key),
                (FILE, t.file_name),
            ] {
                index.track_words.add(slot, field, text);
            }
            index.tracks.push(Facts {
                id: t.id,
                bpm: t
                    .bpm
                    .filter(|b| *b > 0.0)
                    .map(|b| (f64::from(b) * 10.0).round() / 10.0),
                stars: t.stars,
                added: t.added_year.map(f64::from),
                key: parse_key(t.key),
                // Shown by its file's name when it has no title, so ordered by it too.
                title: joined(if t.title.is_empty() {
                    t.file_name
                } else {
                    t.title
                }),
                artist: joined(t.artist),
            });
        }
        for (slot, p) in (0_u32..).zip(playlists) {
            index.playlist_words.add(slot, NAME, p.name);
            index.playlist_words.add(slot, FOLDER, p.folder);
            let mut tracks: Vec<u32> = p
                .tracks
                .iter()
                .filter_map(|t| slot_of.get(t).copied())
                .collect();
            tracks.sort_unstable();
            tracks.dedup();
            index.playlists.push(IndexedPlaylist {
                id: p.id,
                name: joined(p.name),
                tracks,
            });
        }
        index
    }

    /// The whole collection. A track's id is its index in [`Collection::tracks`], a playlist's its place in
    /// [`Collection::all_playlists`]. Separators are left out.
    #[must_use]
    pub fn of_collection(c: &Collection) -> Self {
        let tracks = c
            .collection_tracks()
            .iter()
            .enumerate()
            .filter_map(|(id, t)| TrackDoc::of(c, id, t));
        let playlists = c
            .folders
            .iter()
            .flat_map(|f| f.playlists.iter().map(move |p| (f, p)))
            .enumerate()
            .map(|(id, (f, p))| PlaylistDoc {
                id,
                name: &p.name,
                folder: f
                    .name
                    .as_deref()
                    .filter(|n| *n != TRAKTOR_ROOT_NODE_NAME)
                    .unwrap_or(""),
                tracks: p.tracks.clone(),
            });
        Self::new(tracks, playlists)
    }

    #[must_use]
    pub fn search(&self, query: &str) -> Results {
        self.answer(&Query::parse(query))
    }

    /// [`Self::search`] for a query that may have been dictated: when it finds nothing as it is, once more without the
    /// words people say around a name ("ferry by lumen").
    #[must_use]
    pub fn search_dictated(&self, query: &str) -> Results {
        let whole = Query::parse(query);
        let results = self.answer(&whole);
        if results.is_empty() || results.approximate {
            let bare = self.answer(&whole.bare());
            if !bare.is_empty() && (results.is_empty() || !bare.approximate) {
                return bare;
            }
        }
        results
    }

    fn answer(&self, query: &Query) -> Results {
        if query.is_empty() {
            return Results::default();
        }
        let mut results = self.run(query, false);
        if results.is_empty() && !query.words.is_empty() {
            results = self.run(query, true);
        }
        results
    }

    /// What to play for a spoken request; `None` when it names nothing ("play some music").
    /// Tried in turn: the playlist it names, its title, artist and album, the phrase, and the phrase without the
    /// words around a name. Near spellings only when none of these finds a match.
    #[must_use]
    pub fn spoken(&self, request: &SpokenRequest) -> Option<Spoken> {
        let named_playlist = self.search(request.playlist);
        if let Some(hit) = named_playlist.playlists.first().filter(|p| p.by_name) {
            return Some(Spoken {
                playlist: Some(hit.id),
                tracks: Vec::new(),
            });
        }
        let mut fields = Query::default();
        fields.add_words(request.title, TITLE);
        fields.add_words(request.artist, ARTIST);
        fields.add_words(request.album, ALBUM);
        let whole = Query::parse(request.phrase);
        let bare = whole.bare();
        if fields.is_empty() && bare.is_empty() {
            return None;
        }

        let says_playlist = whole.words.iter().any(|w| w.text.starts_with("playlist"));
        let mut near = None;
        for query in [&fields, &whole, &bare] {
            let results = self.answer(query);
            if results.is_empty() {
                continue;
            }
            let spoken = self.pick(query, &results, says_playlist);
            if !results.approximate {
                return Some(spoken);
            }
            // The last one: without the words around the name, the guess is about the name.
            near = Some(spoken);
        }
        Some(near.unwrap_or_default())
    }

    /// A playlist when the request says so, when only its name matches, or when it is called exactly that and no track is.
    fn pick(&self, query: &Query, results: &Results, says_playlist: bool) -> Spoken {
        let phrase = query.phrase();
        let title_is_phrase = results
            .tracks
            .first()
            .and_then(|id| self.tracks.iter().find(|t| t.id == *id))
            .is_some_and(|t| t.title == phrase);
        let named = results.playlists.first().filter(|p| p.by_name);
        let playlist = named.filter(|hit| {
            says_playlist
                || results.tracks.is_empty()
                || !title_is_phrase
                    && self
                        .playlists
                        .iter()
                        .any(|p| p.id == hit.id && p.name == phrase)
        });
        Spoken {
            playlist: playlist.map(|p| p.id),
            tracks: results.tracks.clone(),
        }
    }

    /// `typos`: for every word; otherwise only for a word that matches nothing anywhere.
    fn run(&self, query: &Query, typos: bool) -> Results {
        let mut track_scores = vec![1_u32; self.tracks.len()];
        // A filter is about tracks, and so is a word tied to one of their fields.
        let by_name = !query.has_filters() && query.words.iter().all(|w| w.fields == ANY);
        let mut playlist_scores = vec![u32::from(by_name); self.playlists.len()];
        let mut approximate = typos;

        for word in &query.words {
            let score = |typos| {
                let (mut tracks, mut in_tracks) =
                    self.track_words
                        .score(word, typos, self.tracks.len(), track_weight);
                if let Some(key) = word.key {
                    for (s, facts) in tracks.iter_mut().zip(&self.tracks) {
                        if facts.key == Some(key) {
                            *s = (*s).max(WHOLE * track_weight(KEY));
                            in_tracks = true;
                        }
                    }
                }
                let (playlists, in_playlists) = if by_name {
                    self.playlist_words
                        .score(word, typos, self.playlists.len(), playlist_weight)
                } else {
                    (Vec::new(), false)
                };
                (tracks, playlists, in_tracks || in_playlists)
            };
            let (mut tracks, mut playlists, found) = score(typos);
            if !found && !typos {
                (tracks, playlists, _) = score(true);
                approximate = true;
            }
            combine(&mut track_scores, &tracks);
            combine(&mut playlist_scores, &playlists);
        }

        // The whole query as a title or a name comes before the same words scattered.
        let phrase = query.phrase();

        let mut matched = vec![false; self.tracks.len()];
        let mut tracks: Vec<(u32, &Facts)> = Vec::new();
        for (slot, facts) in self.tracks.iter().enumerate() {
            if track_scores[slot] == 0 || !query.accepts(facts) {
                continue;
            }
            matched[slot] = true;
            let score = track_scores[slot]
                + phrase_bonus(&facts.title, &phrase)
                + phrase_bonus(&facts.artist, &phrase) / 2;
            tracks.push((score, facts));
        }
        tracks.sort_by(|(a, x), (b, y)| {
            (Reverse(a), Reverse(x.stars), &x.title, x.id).cmp(&(
                Reverse(b),
                Reverse(y.stars),
                &y.title,
                y.id,
            ))
        });

        let mut playlists: Vec<(u32, PlaylistHit, &str)> = Vec::new();
        for (slot, p) in self.playlists.iter().enumerate() {
            let name_score = playlist_scores[slot];
            let matching_tracks = p.tracks.iter().filter(|&&t| matched[t as usize]).count();
            if name_score == 0 && matching_tracks == 0 {
                continue;
            }
            let score = if name_score == 0 {
                0
            } else {
                name_score + phrase_bonus(&p.name, &phrase)
            };
            let hit = PlaylistHit {
                id: p.id,
                by_name: name_score > 0,
                matching_tracks,
            };
            playlists.push((score, hit, &p.name));
        }
        playlists.sort_by(|(a, x, m), (b, y, n)| {
            (Reverse(a), Reverse(x.matching_tracks), m, x.id).cmp(&(
                Reverse(b),
                Reverse(y.matching_tracks),
                n,
                y.id,
            ))
        });

        Results {
            approximate: approximate && !(tracks.is_empty() && playlists.is_empty()),
            tracks: tracks.into_iter().map(|(_, f)| f.id).collect(),
            playlists: playlists.into_iter().map(|(_, hit, _)| hit).collect(),
        }
    }
}

/// Every word must match: a 0 stays 0.
fn combine(total: &mut [u32], word: &[u32]) {
    for (t, w) in total.iter_mut().zip(word) {
        *t = if *t == 0 || *w == 0 { 0 } else { *t + *w };
    }
}

fn phrase_bonus(text: &str, phrase: &str) -> u32 {
    if phrase.is_empty() || text.is_empty() {
        0
    } else if text == phrase {
        400
    } else if text.starts_with(phrase) {
        100
    } else {
        0
    }
}

fn file_stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// RANKING (51 a star) to whole stars, as the playlist table shows them.
fn stars_of(ranking: Option<i32>) -> u8 {
    let stars = (ranking.unwrap_or(0).clamp(0, 255) + 25) / 51;
    u8::try_from(stars).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nml::fixture_collection;

    fn track(id: usize, title: &'static str, artist: &'static str) -> TrackDoc<'static> {
        TrackDoc {
            id,
            title,
            artist,
            ..TrackDoc::default()
        }
    }

    /// Made-up tracks and playlists.
    fn index() -> Index {
        Index::new(
            [
                TrackDoc {
                    album: "Harbour Lights",
                    genre: "Deep House",
                    label: "Paper Boat",
                    comment: "sunrise",
                    comment2: "warm 2:10",
                    key: "8A",
                    bpm: Some(122.0),
                    stars: 4,
                    added_year: Some(2024),
                    ..track(0, "Midnight Ferry", "Røda Säkkijärvi")
                },
                TrackDoc {
                    genre: "Techno",
                    label: "Iron Gate",
                    key: "Am",
                    bpm: Some(127.530_01),
                    stars: 5,
                    added_year: Some(2022),
                    ..track(1, "Ferry", "Lumen")
                },
                TrackDoc {
                    genre: "Techno",
                    label: "Iron Gate",
                    comment: "the midnight tool",
                    key: "1d",
                    bpm: Some(136.0),
                    added_year: Some(2024),
                    ..track(2, "Don't Look Down", "Lumen")
                },
                TrackDoc {
                    file_name: "straßenbahn-take2",
                    ..track(3, "", "")
                },
            ],
            [
                PlaylistDoc {
                    id: 0,
                    name: "Midnight Set",
                    folder: "Autumn",
                    tracks: vec![2, 3],
                },
                PlaylistDoc {
                    id: 1,
                    name: "Warm-up",
                    folder: "Autumn",
                    tracks: vec![0, 1, 0, 99],
                },
                PlaylistDoc {
                    id: 2,
                    name: "Peak",
                    folder: "",
                    tracks: vec![1, 2],
                },
            ],
        )
    }

    fn tracks(query: &str) -> Vec<usize> {
        index().search(query).tracks
    }

    #[test]
    fn words_match_in_any_order_case_and_accent() {
        for (query, expected) in [
            ("midnight ferry", vec![0]),
            ("FERRY midnight", vec![0]),
            ("ferry sakkijarvi", vec![0]),
            ("röda", vec![0]),
            ("roda", vec![0]),
            ("Sa\u{308}kkija\u{308}rvi", vec![0]),
            // The start of a word, then a part of one.
            ("mid fer", vec![0]),
            ("dnigh ferr", vec![0]),
            ("dont look", vec![2]),
            ("don’t", vec![2]),
            ("strassenbahn", vec![3]),
            // Every word must match.
            ("ferry lumen paper", vec![]),
            ("", vec![]),
            ("  - ", vec![]),
        ] {
            assert_eq!(tracks(query), expected, "{query}");
        }
    }

    #[test]
    fn any_field_matches_and_names_come_first() {
        for (query, expected) in [
            // The exact title before the longer one, whatever the stars say.
            ("ferry", vec![1, 0]),
            // A title before a comment.
            ("midnight", vec![0, 2]),
            // Both by artist: the stars decide.
            ("lumen", vec![1, 2]),
            ("harbour", vec![0]),
            ("paper boat", vec![0]),
            ("warm", vec![0]),
            ("deep house", vec![0]),
        ] {
            assert_eq!(tracks(query), expected, "{query}");
        }
    }

    #[test]
    fn filters_narrow() {
        for (query, expected) in [
            ("bpm:120-128", vec![1, 0]),
            ("bpm:128-120", vec![1, 0]),
            ("120-128 bpm", vec![1, 0]),
            ("128bpm", vec![1]),
            ("BPM: 128", vec![1]),
            ("bpm:127.5", vec![1]),
            ("bpm:127", vec![]),
            ("bpm:>127.5", vec![2]),
            ("bpm:>=127,5", vec![1, 2]),
            ("bpm:<123", vec![0]),
            ("bpm:130+", vec![2]),
            ("bpm:130-", vec![2]),
            ("rating:5", vec![1]),
            ("rating:4+", vec![1, 0]),
            ("stars:0", vec![2, 3]),
            ("added:2024", vec![0, 2]),
            ("added:<2024", vec![1]),
            ("label:iron", vec![1, 2]),
            ("label:\"iron gate\" bpm:130+", vec![2]),
            ("label: iron bpm: 136", vec![2]),
            ("artist:ferry", vec![]),
            ("title:midnight", vec![0]),
            ("comment:warm", vec![0]),
            ("comment:midnight", vec![2]),
            ("techno bpm:<130", vec![1]),
        ] {
            assert_eq!(tracks(query), expected, "{query}");
        }
    }

    #[test]
    fn half_typed_filters_filter_nothing_yet() {
        assert_eq!(tracks("lumen bpm:"), [1, 2]);
        assert_eq!(tracks("lumen bpm:>"), [1, 2]);
        assert_eq!(tracks("lumen label:\"iron g"), [1, 2]);
        assert_eq!(tracks("bpm:"), [0_usize; 0]);
        // Not a filter: two words.
        assert_eq!(tracks("ferry:midnight"), [0]);
    }

    #[test]
    fn a_key_matches_however_it_is_written() {
        for query in ["key:8A", "key:Am", "key:1m", "key:\"A minor\"", "8a", "1M"] {
            assert_eq!(tracks(query), [1, 0], "{query}");
        }
        for query in ["key:8B", "key:C", "key:1d", "8b"] {
            assert_eq!(tracks(query), [2], "{query}");
        }
        assert_eq!(tracks("key:8"), [0]);
    }

    #[test]
    fn keys_on_the_wheel() {
        for (camelot, open, musical) in [
            ("1A", "6m", "G#m"),
            ("1B", "6d", "B"),
            ("2A", "7m", "Ebm"),
            ("3B", "8d", "Db"),
            ("5A", "10m", "Cm"),
            ("6B", "11d", "Bb"),
            ("8A", "1m", "Am"),
            ("8B", "1d", "Cmaj"),
            ("10A", "3m", "Bmin"),
            ("11A", "4m", "F♯m"),
            ("12A", "5m", "C#m"),
            ("12B", "5d", "E"),
        ] {
            let key = parse_key(camelot);
            assert!(key.is_some(), "{camelot}");
            assert_eq!(parse_key(open), key, "{open}");
            assert_eq!(parse_key(musical), key, "{musical}");
        }
        for not_a_key in ["", "13A", "0A", "8", "8C", "H", "Amx"] {
            assert_eq!(parse_key(not_a_key), None, "{not_a_key}");
        }
    }

    #[test]
    fn typos_are_forgiven_only_when_nothing_matches() {
        for (query, expected) in [
            ("midnigth", vec![0, 2]),
            ("mdnight ferry", vec![0]),
            ("sakijarvi", vec![0]),
            ("harbor", vec![0]),
            // Still being typed.
            ("mindi", vec![0, 2]),
            // Too short to guess at.
            ("fxy", vec![]),
            ("zzzzzzzz", vec![]),
        ] {
            let r = index().search(query);
            assert_eq!(r.tracks, expected, "{query}");
            assert_eq!(r.approximate, !expected.is_empty(), "{query}");
        }
        assert!(!index().search("ferry").approximate);
    }

    #[test]
    fn a_word_that_only_matches_elsewhere_still_gets_its_typos() {
        // "dawn" is a word of its own, so only the second pass reads it as "down".
        let index = Index::new(
            [track(0, "Look Down", "Lumen"), track(1, "Dawn", "Other")],
            [],
        );
        let r = index.search("look dawn");
        assert_eq!((r.tracks, r.approximate), (vec![0], true));
    }

    #[test]
    fn playlists_by_name_then_by_what_they_hold() {
        let hit = |id, by_name, matching_tracks| PlaylistHit {
            id,
            by_name,
            matching_tracks,
        };
        // "Midnight Set" by name; the others hold a match. A track listed twice counts once.
        assert_eq!(
            index().search("midnight").playlists,
            [hit(0, true, 1), hit(2, false, 1), hit(1, false, 1)]
        );
        assert_eq!(
            index().search("autumn").playlists,
            [hit(0, true, 0), hit(1, true, 0)]
        );
        assert_eq!(index().search("set autumn").playlists, [hit(0, true, 0)]);
        assert_eq!(index().search("warm up").playlists, [hit(1, true, 0)]);
        // Metadata finds the playlists that hold it, most first.
        assert_eq!(
            index().search("label:iron").playlists,
            [hit(2, false, 2), hit(0, false, 1), hit(1, false, 1)]
        );
        // A filter is about tracks, so a name alone is no match.
        assert_eq!(index().search("peak bpm:120").playlists, []);
    }

    #[test]
    fn dictated_queries() {
        for (query, expected) in [
            ("ferry by lumen", vec![1]),
            ("play the midnight ferry", vec![0]),
            ("play deep house music", vec![0]),
            // A filter keeps its word.
            ("play title:the ferry", vec![]),
            // What the box finds stays as it is.
            ("the midnight", vec![2]),
            ("midnigth", vec![0, 2]),
            ("play some music", vec![]),
        ] {
            assert_eq!(index().search_dictated(query).tracks, expected, "{query}");
        }
    }

    #[test]
    fn spoken_requests() {
        let said = |phrase| SpokenRequest {
            phrase,
            ..SpokenRequest::default()
        };
        let index = index();
        for (request, playlist, tracks) in [
            (said("midnight ferry"), None, vec![0]),
            // The words around a name.
            (said("ferry by lumen"), None, vec![1]),
            (said("play some deep house"), None, vec![0]),
            // They count where they are part of a match: "the midnight tool" is a comment.
            (said("the midnight"), None, vec![2]),
            // A playlist: asked for, called exactly that, or the only thing with that name.
            (said("midnight playlist"), Some(0), vec![0, 2]),
            (said("my warm-up playlist"), Some(1), vec![]),
            (said("Midnight Set"), Some(0), vec![]),
            (said("peak"), Some(2), vec![]),
            (said("midnight"), None, vec![0, 2]),
            // Misheard.
            (said("play the midnigth fery"), None, vec![0]),
            (said("zzzzzzzz"), None, vec![]),
            // What the assistant took apart comes first.
            (
                SpokenRequest {
                    phrase: "midnight ferry",
                    title: "Ferry",
                    artist: "Lumen",
                    ..SpokenRequest::default()
                },
                None,
                vec![1],
            ),
            (
                SpokenRequest {
                    phrase: "warm up",
                    playlist: "warm up",
                    ..SpokenRequest::default()
                },
                Some(1),
                vec![],
            ),
        ] {
            assert_eq!(
                index.spoken(&request),
                Some(Spoken { playlist, tracks }),
                "{request:?}"
            );
        }
        for nothing in ["", "play some music", "play music please"] {
            assert_eq!(index.spoken(&said(nothing)), None, "{nothing}");
        }
    }

    #[test]
    fn the_fixture_collection() {
        let c = fixture_collection();
        let index = Index::of_collection(&c);
        let titles = |q: &str| -> Vec<String> {
            index
                .search(q)
                .tracks
                .iter()
                .filter_map(|&i| c.track(i).and_then(|t| t.title.clone()))
                .collect()
        };
        assert_eq!(
            titles("alpha"),
            ["Alpha Drift", "Alpha Drift (Archive Cut)"]
        );
        assert_eq!(titles("fixture album"), ["Alpha Drift"]);
        assert_eq!(titles("psytech bpm:<130"), ["Alpha Drift", "Beta Pulse"]);
        // By its file's name, stored NFD.
        assert_eq!(titles("café noir"), ["Cafe Accent"]);
        assert_eq!(titles("===="), [""; 0]);
        let playlists: Vec<_> = c.all_playlists().collect();
        let hits = index.search("gig night").playlists;
        assert_eq!(playlists[hits[0].id].name, "Gig Night");
        assert!(hits[0].by_name);
    }

    #[test]
    fn stars_round_like_the_table() {
        for (ranking, stars) in [
            (None, 0),
            (Some(20), 0),
            (Some(51), 1),
            (Some(60), 1),
            (Some(255), 5),
        ] {
            assert_eq!(stars_of(ranking), stars, "{ranking:?}");
        }
    }
}
