//! Crates (ADR 20261025-54, "Crates"): named lists of tracks Toni wants to find
//! and hear, inside a genre but apart from its seed-driven queue, e.g. P →
//! "Looney Boon Hug Halloween 2026", a friend's set. Items are known by artist
//! and title until a playable source is found for them. Also `CrateMatch` (keys,
//! names, title matching), `CrateVerdicts`, and `CrateService.NeedsReading`.

use serde::{Deserialize, Serialize};

use super::names;
use super::state::{Decision, Pass1, TrackState};
use crate::text::{Re, contains_ignore_case, eq_ignore_case, escape_data_string, utf16_len};
use crate::time::DateTimeOffset;

#[derive(Debug, Clone, PartialEq)]
pub struct Crate {
    pub id: String,
    pub name: String,
    pub genre: String,
    /// Where the list came from: "friend's set, SoundCloud Forest".
    pub note: Option<String>,
    pub created_at: DateTimeOffset,
    pub items: Vec<CrateItem>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CrateItem {
    /// "crate:&lt;crate id&gt;:&lt;artist&gt;--&lt;title&gt;"; also the key of its triage ("track") events.
    pub key: String,
    pub crate_id: String,
    pub artist: String,
    pub title: String,
    /// The account shown under the title where Toni found it (SoundCloud).
    pub uploader: Option<String>,
    /// A release name from the source, when it showed one.
    pub release: Option<String>,
    pub note: Option<String>,
    /// A link that goes with the note: "Original for sale ↗", "Free on Ektoplazm ↗".
    pub link: Option<String>,
    pub pos: i32,
    pub resolution: Option<CrateResolution>,
}

impl CrateItem {
    /// An item known only by these, as tests and the add form make one.
    #[must_use]
    pub fn new(key: &str, crate_id: &str, artist: &str, title: &str) -> Self {
        Self {
            key: key.to_owned(),
            crate_id: crate_id.to_owned(),
            artist: artist.to_owned(),
            title: title.to_owned(),
            uploader: None,
            release: None,
            note: None,
            link: None,
            pos: 0,
            resolution: None,
        }
    }

    #[must_use]
    pub fn truncated(&self) -> bool {
        is_truncated(Some(&self.title))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CrateStatus {
    /// Also what a resolution without a status reads as, like the C# enum's default.
    #[default]
    Found,
    Ambiguous,
    NotFound,
}

/// A choice offered when a lookup could not tell: a Discogs release, or a track on a Bandcamp release.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CrateCandidate {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(rename = "discogs", default, skip_serializing_if = "Option::is_none")]
    pub discogs_id: Option<i64>,
    #[serde(rename = "tid", default, skip_serializing_if = "Option::is_none")]
    pub track_id: Option<i64>,
    #[serde(rename = "release", default, skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
}

/// What finding a crate item came to, saved in the log so every device sees it.
/// "Owned" is not stored: it is the collection's answer, asked every time.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CrateResolution {
    #[serde(default)]
    pub status: CrateStatus,
    /// "bandcamp" (plays in the player bar), "beatport" (a buy link only: its
    /// previews need API access, so it is heard on Beatport) or "soundcloud"
    /// (plays in its widget, behind the SoundCloud feature flag).
    #[serde(rename = "src", default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The track's page: a Bandcamp track or release, or a SoundCloud track.
    #[serde(rename = "page", default, skip_serializing_if = "Option::is_none")]
    pub page_url: Option<String>,
    /// The Bandcamp page the track was read from, for the audio endpoint's `?release=`.
    #[serde(rename = "release", default, skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    #[serde(rename = "tid", default, skip_serializing_if = "Option::is_none")]
    pub track_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(rename = "rtitle", default, skip_serializing_if = "Option::is_none")]
    pub release_title: Option<String>,
    #[serde(rename = "date", default, skip_serializing_if = "Option::is_none")]
    pub released: Option<String>,
    #[serde(rename = "dur", default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// The track on Beatport, as a second buy link beside Bandcamp, or the only one.
    #[serde(rename = "bp", default, skip_serializing_if = "Option::is_none")]
    pub beatport_url: Option<String>,
    /// Free or name-your-price on its store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free: Option<bool>,
    /// How it was found: "discogs", "guess", "pasted", "picked", "oembed", "research" (a shipped starter batch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(rename = "discogs", default, skip_serializing_if = "Option::is_none")]
    pub discogs_url: Option<String>,
    /// "Artist – Release (Label, 2024)" on Discogs, shown when nothing plays.
    #[serde(rename = "dtitle", default, skip_serializing_if = "Option::is_none")]
    pub discogs_title: Option<String>,
    #[serde(rename = "cands", default, skip_serializing_if = "Option::is_none")]
    pub candidates: Option<Vec<CrateCandidate>>,
    #[serde(rename = "msg", default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Where one crate item stands, as shown and filtered on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CrateItemState {
    Pending,
    Found,
    Ambiguous,
    NotFound,
    Owned,
}

/// What Toni made of a crate track by ear: the "track" events the list's player
/// writes, read back as one badge. Skipping is "heard once, not for me".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CrateVerdict {
    Unheard,
    Skipped,
    Maybe,
    Liked,
    Rated,
    Buy,
    Bought,
}

/// The chips over a crate's list. "To hear" is the default, so skipped tracks get out of the way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CrateFilter {
    ToHear,
    Skipped,
    Maybe,
    Liked,
    ToBuy,
    NotFound,
    All,
}

/// The strongest thing said about a track: bought, then buy, skip, a rating, like, maybe.
#[must_use]
pub fn verdict_of(t: Option<&TrackState>) -> CrateVerdict {
    let Some(t) = t else {
        return CrateVerdict::Unheard;
    };
    if t.bought {
        CrateVerdict::Bought
    } else if t.decision == Some(Decision::Buy) {
        CrateVerdict::Buy
    } else if t.pass1 == Some(Pass1::Skip) {
        CrateVerdict::Skipped
    } else if t.rating.is_some_and(|r| r >= 1) {
        CrateVerdict::Rated
    } else if t.pass1 == Some(Pass1::Like) {
        CrateVerdict::Liked
    } else if t.pass1 == Some(Pass1::Maybe) {
        CrateVerdict::Maybe
    } else {
        CrateVerdict::Unheard
    }
}

#[must_use]
pub fn filter_matches(filter: CrateFilter, state: CrateItemState, verdict: CrateVerdict) -> bool {
    match filter {
        CrateFilter::ToHear => verdict == CrateVerdict::Unheard && state != CrateItemState::Owned,
        CrateFilter::Skipped => verdict == CrateVerdict::Skipped,
        CrateFilter::Maybe => verdict == CrateVerdict::Maybe,
        CrateFilter::Liked => matches!(verdict, CrateVerdict::Liked | CrateVerdict::Rated),
        CrateFilter::ToBuy => verdict == CrateVerdict::Buy,
        CrateFilter::NotFound => {
            matches!(
                state,
                CrateItemState::Pending | CrateItemState::NotFound | CrateItemState::Ambiguous
            )
        }
        CrateFilter::All => true,
    }
}

#[must_use]
pub fn filter_label(f: CrateFilter) -> &'static str {
    match f {
        CrateFilter::ToHear => "To hear",
        CrateFilter::Skipped => "Skipped",
        CrateFilter::Maybe => "Maybe",
        CrateFilter::Liked => "Liked",
        CrateFilter::ToBuy => "To buy",
        CrateFilter::NotFound => "Not found",
        CrateFilter::All => "All",
    }
}

/// The badge: "Unheard", "✗ Skipped", "? Maybe", "♥ Liked", "★4", "🛒 Buy", "✓ Bought".
#[must_use]
pub fn badge(v: CrateVerdict, rating: Option<i32>) -> String {
    match v {
        CrateVerdict::Skipped => "✗ Skipped".into(),
        CrateVerdict::Maybe => "? Maybe".into(),
        CrateVerdict::Liked => "♥ Liked".into(),
        CrateVerdict::Rated => format!("★{}", rating.map(|r| r.to_string()).unwrap_or_default()),
        CrateVerdict::Buy => "🛒 Buy".into(),
        CrateVerdict::Bought => "✓ Bought".into(),
        CrateVerdict::Unheard => "Unheard".into(),
    }
}

#[must_use]
pub fn explain(v: CrateVerdict) -> &'static str {
    match v {
        CrateVerdict::Skipped => "Heard once, not for me",
        CrateVerdict::Maybe => "Heard, maybe: decide later",
        CrateVerdict::Liked => "Heard and liked: rate it",
        CrateVerdict::Rated => "Rated",
        CrateVerdict::Buy => "On the buy list",
        CrateVerdict::Bought => "Bought",
        CrateVerdict::Unheard => "Not heard yet",
    }
}

/// `CrateService.NeedsReading`: a Bandcamp find known only by its page (a shipped
/// research result) needs that one page read, by URL, before it plays in the bar.
#[must_use]
pub fn needs_reading(item: &CrateItem) -> bool {
    item.resolution.as_ref().is_some_and(|r| {
        r.status == CrateStatus::Found
            && r.source.as_deref() == Some("bandcamp")
            && r.track_id.is_none()
            && r.page_url.is_some()
    })
}

pub const KEY_PREFIX: &str = "crate:";

static NON_SLUG: Re = Re::new(r"[^a-z0-9]+");
static TRUNCATED_MARK: Re = Re::new(r"(?i)\(\s*truncated\s*\)|\btruncated\)?$");
static BEATPORT_PATH: Re = Re::new(r"(?i)^/(?:[a-z]{2}/)?(track|release)/[^/]+/\d+/?$");
static BRACKETED: Re = Re::new(r"\([^)]*\)");
static UPLOADER_SPLIT: Re = Re::new(r"\s*,\s*|\s+-\s+");
static FROM_BRACKET: Re = Re::new(r"\(.*$");
static SUBDOMAIN: Re = Re::new(r"^[a-z0-9][a-z0-9-]*$");

#[must_use]
pub fn slug(text: Option<&str>) -> String {
    NON_SLUG
        .get()
        .replace_all(&names::normalize(text), "-")
        .trim_matches('-')
        .to_owned()
}

#[must_use]
pub fn item_key(crate_id: &str, artist: &str, title: &str) -> String {
    format!(
        "{KEY_PREFIX}{crate_id}:{}--{}",
        slug(Some(artist)),
        slug(Some(title))
    )
}

/// The crate an item or track key belongs to; `None` for any other key.
#[must_use]
pub fn crate_of(key: Option<&str>) -> Option<&str> {
    let rest = key?.strip_prefix(KEY_PREFIX)?;
    let end = rest.find(':')?;
    if end > 0 { Some(&rest[..end]) } else { None }
}

/// A title cut off in the screenshots: "Self R… (truncated)".
#[must_use]
pub fn is_truncated(title: Option<&str>) -> bool {
    title.is_some_and(|t| t.contains('…') || contains_ignore_case(t, "truncated"))
}

/// What can be searched for: the part before "…", without the "(truncated)" mark.
#[must_use]
pub fn search_title(title: Option<&str>) -> String {
    let Some(title) = title.filter(|t| !t.trim().is_empty()) else {
        return String::new();
    };
    let mut t = title;
    if let Some(cut) = t.find('…') {
        t = &t[..cut];
    }
    let mut t = TRUNCATED_MARK.get().replace_all(t, " ").trim().to_owned();
    // An opening bracket the cut left unclosed: "The Cosmos Welcomes You (Psilocybin Intellig".
    if let Some(open) = t.rfind('(')
        && !t[open..].contains(')')
        && is_truncated(Some(title))
    {
        t = t[..open].trim().to_owned();
    }
    t
}

/// How well a store's track title fits an item: 3 the same title (with an
/// artist in common), 2 the same title, 2 "Artist - Title" as Bandcamp
/// compilations write it, 1 a truncated title's start; 0 no match.
#[must_use]
pub fn title_score(item: &CrateItem, candidate_title: &str, candidate_artist: Option<&str>) -> i32 {
    let wanted = names::title_key(Some(&search_title(Some(&item.title))));
    let got = names::title_key(Some(candidate_title));
    if wanted.is_empty() || got.is_empty() {
        return 0;
    }
    let artists = names::artist_keys(Some(&item.artist));
    let same_artist = !names::artist_keys(candidate_artist).is_disjoint(&artists);
    if got == wanted {
        return if same_artist { 3 } else { 2 };
    }
    if got.ends_with(&format!(" {wanted}"))
        && artists.iter().any(|a| got.starts_with(&format!("{a} ")))
    {
        return 2;
    }
    if item.truncated()
        && utf16_len(&wanted) >= 3
        && (got.starts_with(&wanted)
            || artists
                .iter()
                .any(|a| got.starts_with(&format!("{a} {wanted}"))))
    {
        return 1;
    }
    0
}

/// A release in a label's list worth opening for this item: its title is the track's (a single) or Discogs' release.
#[must_use]
pub fn release_worth_opening(
    item: &CrateItem,
    release_title: &str,
    discogs_release_title: Option<&str>,
) -> bool {
    let r = names::title_key(Some(release_title));
    if r.is_empty() {
        return false;
    }
    let t = names::title_key(Some(&search_title(Some(&item.title))));
    if !t.is_empty() && (r == t || r.contains(&t) || (item.truncated() && r.starts_with(&t))) {
        return true;
    }
    let d = names::title_key(discogs_release_title);
    !d.is_empty() && (r == d || r.contains(&d) || d.contains(&r))
}

fn search_query(item: &CrateItem) -> String {
    escape_data_string(
        format!(
            "{} {}",
            first_artist(&item.artist),
            search_title(Some(&item.title))
        )
        .trim(),
    )
}

/// Bandcamp's search page, opened in Toni's own browser tab. The server never calls it (robots.txt).
#[must_use]
pub fn bandcamp_search_url(item: &CrateItem) -> String {
    format!(
        "https://bandcamp.com/search?item_type=t&q={}",
        search_query(item)
    )
}

/// Beatport's search page, likewise in Toni's tab; the app never fetches Beatport.
#[must_use]
pub fn beatport_search_url(item: &CrateItem) -> String {
    format!(
        "https://www.beatport.com/search/tracks?q={}",
        search_query(item)
    )
}

/// SoundCloud's search page, likewise in Toni's tab.
#[must_use]
pub fn soundcloud_search_url(item: &CrateItem) -> String {
    format!(
        "https://soundcloud.com/search/sounds?q={}",
        search_query(item)
    )
}

/// A Beatport track or release page: https://www.beatport.com/track/&lt;slug&gt;/&lt;id&gt;.
#[must_use]
pub fn is_beatport_url(url: Option<&str>) -> bool {
    let Some(u) = url.and_then(|u| url::Url::parse(u.trim()).ok()) else {
        return false;
    };
    u.scheme() == "https"
        && u.host_str().is_some_and(|h| {
            eq_ignore_case(h, "beatport.com") || eq_ignore_case(h, "www.beatport.com")
        })
        && BEATPORT_PATH.get().is_match(u.path())
}

#[must_use]
pub fn first_artist(artist: &str) -> String {
    let without_brackets = BRACKETED.get().replace_all(artist, " ");
    names::split_artists(Some(&without_brackets))
        .into_iter()
        .next()
        .unwrap_or_else(|| artist.to_owned())
}

/// The Bandcamp subdomains worth a checked guess: the first artist, then the uploader's names.
#[must_use]
pub fn bandcamp_guesses(item: &CrateItem, max: usize) -> Vec<String> {
    let mut candidates = vec![first_artist(&item.artist)];
    if let Some(uploader) = item.uploader.as_deref().filter(|u| !u.trim().is_empty()) {
        candidates.extend(
            UPLOADER_SPLIT
                .get()
                .split(uploader)
                .map(|n| FROM_BRACKET.get().replace_all(n, "").into_owned()),
        );
    }
    let mut out: Vec<String> = Vec::new();
    for s in candidates.iter().map(|n| names::bandcamp_slug_guess(n)) {
        let len = utf16_len(&s);
        if len > 1 && len <= 63 && SUBDOMAIN.get().is_match(&s) && !out.contains(&s) {
            out.push(s);
        }
    }
    out.truncate(max);
    out.into_iter()
        .map(|s| format!("https://{s}.bandcamp.com"))
        .collect()
}

/// The widget's address for a SoundCloud track (the official embed player).
#[must_use]
pub fn soundcloud_widget_url(track_page: &str) -> String {
    format!(
        "https://w.soundcloud.com/player/?url={}&auto_play=true&hide_related=true&show_comments=false&show_reposts=false&show_teaser=false&visual=false",
        escape_data_string(track_page)
    )
}

#[cfg(test)]
mod tests {
    //! The CrateModelTests cases that need no starter list, and the badge and
    //! Beatport cases of CrateResearchTests (tests/server-unit).
    use super::*;

    #[test]
    fn truncated_titles_search_by_what_is_left() {
        for (title, expected) in [
            ("Self R… (truncated)", "Self R"),
            (
                "The Cosmos Welcomes You (Psilocybin Intellig… truncated)",
                "The Cosmos Welcomes You",
            ),
            ("Wagwan (Original Mix)", "Wagwan (Original Mix)"),
            ("(truncated)", ""),
        ] {
            assert_eq!(search_title(Some(title)), expected);
        }
    }

    #[test]
    fn guesses_are_the_artist_then_the_uploader() {
        let item = CrateItem {
            uploader: Some("Karawara Records".into()),
            ..CrateItem::new("k", "c", "Vahati & Creepy Deep", "Black Moon")
        };
        assert_eq!(
            bandcamp_guesses(&item, 2),
            [
                "https://vahati.bandcamp.com",
                "https://karawararecords.bandcamp.com"
            ]
        );
        let bosmer = CrateItem {
            uploader: Some("Bosmer - Pralayah Records".into()),
            ..CrateItem::new("k", "c", "Bosmer", "Arrow to the Knee")
        };
        assert_eq!(
            bandcamp_guesses(&bosmer, 3),
            [
                "https://bosmer.bandcamp.com",
                "https://pralayahrecords.bandcamp.com"
            ]
        );
    }

    #[test]
    fn bandcamp_search_opens_in_a_tab_with_artist_and_title() {
        let item = CrateItem::new("k", "c", "Raveen ft. Mafia", "Buried Tech");
        assert_eq!(
            bandcamp_search_url(&item),
            "https://bandcamp.com/search?item_type=t&q=Raveen%20Buried%20Tech"
        );
        assert_eq!(
            beatport_search_url(&item),
            "https://www.beatport.com/search/tracks?q=Raveen%20Buried%20Tech"
        );
        assert_eq!(
            soundcloud_search_url(&item),
            "https://soundcloud.com/search/sounds?q=Raveen%20Buried%20Tech"
        );
    }

    #[test]
    fn beatport_track_and_release_urls_are_recognised() {
        for (url, ok) in [
            ("https://www.beatport.com/track/patch-hell/19283746", true),
            ("https://beatport.com/release/testimony-20/4930160", true),
            ("https://www.beatport.com/de/track/x/1", true),
            ("https://www.beatport.com/search?q=x", false),
            ("http://www.beatport.com/track/x/1", false),
            ("https://beatport.com.evil.example/track/x/1", false),
        ] {
            assert_eq!(is_beatport_url(Some(url)), ok, "{url}");
        }
        assert!(!is_beatport_url(None));
    }

    #[test]
    fn verdicts_read_as_one_badge_and_filter_into_chips() {
        let t = |pass1, rating, decision, bought| TrackState {
            pass1,
            rating,
            decision,
            bought,
            heard: true,
            ..TrackState::new("k")
        };

        assert_eq!(verdict_of(None), CrateVerdict::Unheard);
        assert_eq!(
            verdict_of(Some(&t(None, None, None, false))),
            CrateVerdict::Unheard
        ); // undone: heard, no verdict
        assert_eq!(
            verdict_of(Some(&t(Some(Pass1::Skip), None, None, false))),
            CrateVerdict::Skipped
        );
        assert_eq!(
            verdict_of(Some(&t(Some(Pass1::Maybe), None, None, false))),
            CrateVerdict::Maybe
        );
        assert_eq!(
            verdict_of(Some(&t(Some(Pass1::Like), None, None, false))),
            CrateVerdict::Liked
        );
        assert_eq!(
            verdict_of(Some(&t(Some(Pass1::Like), Some(4), None, false))),
            CrateVerdict::Rated
        );
        assert_eq!(
            verdict_of(Some(&t(
                Some(Pass1::Like),
                Some(4),
                Some(Decision::Buy),
                false
            ))),
            CrateVerdict::Buy
        );
        assert_eq!(
            verdict_of(Some(&t(
                Some(Pass1::Like),
                Some(4),
                Some(Decision::Buy),
                true
            ))),
            CrateVerdict::Bought
        );
        assert_eq!(badge(CrateVerdict::Rated, Some(4)), "★4");

        assert!(filter_matches(
            CrateFilter::ToHear,
            CrateItemState::NotFound,
            CrateVerdict::Unheard
        ));
        assert!(!filter_matches(
            CrateFilter::ToHear,
            CrateItemState::Found,
            CrateVerdict::Skipped
        ));
        assert!(!filter_matches(
            CrateFilter::ToHear,
            CrateItemState::Owned,
            CrateVerdict::Unheard
        ));
        assert!(filter_matches(
            CrateFilter::Liked,
            CrateItemState::Found,
            CrateVerdict::Rated
        ));
        assert!(filter_matches(
            CrateFilter::NotFound,
            CrateItemState::Pending,
            CrateVerdict::Unheard
        ));
        assert!(!filter_matches(
            CrateFilter::NotFound,
            CrateItemState::Found,
            CrateVerdict::Unheard
        ));
        assert_eq!(filter_label(CrateFilter::ToBuy), "To buy");
        assert_eq!(explain(CrateVerdict::Skipped), "Heard once, not for me");
    }

    #[test]
    fn keys_and_title_scores() {
        assert_eq!(
            item_key("c1", "Tengri & Jahbo", "Patch Hell"),
            "crate:c1:tengri-and-jahbo--patch-hell"
        );
        assert_eq!(crate_of(Some("crate:c1:a--b")), Some("c1"));
        assert_eq!(crate_of(Some("crate::a")), None);
        assert_eq!(crate_of(Some("crate:c1")), None);
        assert_eq!(crate_of(Some("bandcamp:1")), None);
        assert_eq!(crate_of(None), None);

        let item = CrateItem::new("k", "c", "Atriohm", "Shesharka");
        assert_eq!(title_score(&item, "Shesharka", Some("Atriohm")), 3);
        assert_eq!(
            title_score(&item, "Shesharka (Original Mix)", Some("Various")),
            2
        );
        assert_eq!(
            title_score(&item, "Atriohm - Shesharka", Some("Various")),
            2
        );
        assert_eq!(title_score(&item, "Other", Some("Atriohm")), 0);
        let cut = CrateItem::new(
            "k",
            "c",
            "NoizeBug",
            "The Cosmos Welcomes You (Psilocybin Intellig… truncated)",
        );
        assert_eq!(
            title_score(
                &cut,
                "The Cosmos Welcomes You (Psilocybin Intelligence Remix)",
                Some("NoizeBug")
            ),
            1
        );
        assert!(release_worth_opening(&cut, "The Cosmos Welcomes You", None));
        assert!(!release_worth_opening(
            &item,
            "Other",
            Some("Hell Patches EP")
        ));
        assert!(release_worth_opening(
            &item,
            "Hell Patches EP",
            Some("Hell Patches")
        ));
        assert!(soundcloud_widget_url("https://soundcloud.com/a/b").starts_with("https://w.soundcloud.com/player/?url=https%3A%2F%2Fsoundcloud.com%2Fa%2Fb&auto_play"));
    }

    #[test]
    fn needs_reading_is_a_bandcamp_find_without_a_track_id() {
        let mut item = CrateItem::new("k", "c", "A", "B");
        assert!(!needs_reading(&item));
        item.resolution = Some(CrateResolution {
            source: Some("bandcamp".into()),
            page_url: Some("https://a.bandcamp.com/track/b".into()),
            ..CrateResolution::default()
        });
        assert!(needs_reading(&item));
        item.resolution.as_mut().unwrap().track_id = Some(1);
        assert!(!needs_reading(&item));
    }
}
