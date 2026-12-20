//! `ReleaseMatch`: a release as a store-independent key (ADR 20261025-54 §4.3).
//! A release heard on Beatport must stay heard when Bandcamp or Discogs lists
//! it. Stores spell the same release differently ("DS054 - Terror Protocol EP"
//! vs "Terror Protocol EP", "V.1" vs "Vol. 1"), so the key is the catalogue
//! number when known, else the normalised title, checked against the label and
//! artists when both sides have them.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use super::names;
use crate::text::{Re, upper_invariant, utf16_len};

// A leading catalogue number: "DS054 - ", "ER031 ", "[CARN012] ". The lookahead
// needs a backtracking engine, as in .NET: "DS054 " alone matches as "DS05".
const LEADING_CATALOG: &str =
    r"^\s*[\[\(]?(?<cat>[A-Za-z]{2,8}\s?-?\d{2,5})[\]\)]?\s*(?:[-–:|]\s*)?(?=\S)";
static VOLUME: Re = Re::new(r"\b(?:volume|vol|v)\s*(\d+)\b");
static NON_CATALOG: Re = Re::new(r"[^A-Z0-9]");
static CATALOG_NUMBER: Re = Re::new(r"^([A-Z]+)0*(\d+)$");

#[allow(clippy::expect_used)] // a literal pattern; the tests run it
fn leading_catalog() -> &'static fancy_regex::Regex {
    static RE: OnceLock<fancy_regex::Regex> = OnceLock::new();
    RE.get_or_init(|| fancy_regex::Regex::new(LEADING_CATALOG).expect("static regex compiles"))
}

/// Titles shorter than this (UTF-16 units) match only with a label or catalogue number to back them.
const MIN_TITLE_ONLY: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseMatch {
    pub title_key: String,
    pub label_key: Option<String>,
    pub artists: BTreeSet<String>,
    pub catalog: Option<String>,
}

impl ReleaseMatch {
    /// `None` when there is neither a title nor a catalogue number.
    #[must_use]
    pub fn from(
        title: Option<&str>,
        label: Option<&str>,
        artist: Option<&str>,
        catalog: Option<&str>,
    ) -> Option<Self> {
        let blank = |s: Option<&str>| s.is_none_or(|s| s.trim().is_empty());
        if blank(title) && blank(catalog) {
            return None;
        }
        let mut t = title.unwrap_or("");
        let mut cat = normalize_catalog(catalog);
        // A regex error here is the backtrack limit on a pathological title: no catalogue then.
        if let Ok(Some(m)) = leading_catalog().captures(t)
            && let Some(whole) = m.get(0)
            && t.len() > whole.end()
        {
            if cat.is_none() {
                cat = normalize_catalog(m.name("cat").map(|c| c.as_str()));
            }
            t = &t[whole.end()..];
        }
        let key = VOLUME
            .get()
            .replace_all(&names::normalize(Some(t)), "v ${1}")
            .into_owned();
        let label_key = names::normalize(label);
        Some(Self {
            title_key: key,
            label_key: if label_key.is_empty() {
                None
            } else {
                Some(label_key)
            },
            artists: names::artist_keys(artist),
            catalog: cat,
        })
    }

    #[must_use]
    pub fn matches(&self, other: &Self) -> bool {
        let labels_agree = match (&self.label_key, &other.label_key) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        if let (Some(a), Some(b)) = (&self.catalog, &other.catalog) {
            return a == b && labels_agree;
        }

        if self.title_key.is_empty() || self.title_key != other.title_key || !labels_agree {
            return false;
        }
        if !self.artists.is_empty()
            && !other.artists.is_empty()
            && self.artists.is_disjoint(&other.artists)
        {
            return false;
        }
        utf16_len(&self.title_key) >= MIN_TITLE_ONLY
            || (self.label_key.is_some() && other.label_key.is_some())
    }
}

fn normalize_catalog(catalog: Option<&str>) -> Option<String> {
    let catalog = catalog.filter(|c| !c.trim().is_empty())?;
    let c = NON_CATALOG
        .get()
        .replace_all(&upper_invariant(catalog), "")
        .into_owned();
    // "ER31" and "ER031" are the same number.
    Some(match CATALOG_NUMBER.get().captures(&c) {
        Some(m) => format!("{}{}", &m[1], &m[2]),
        None => c,
    })
}

#[cfg(test)]
mod tests {
    //! ReleaseMatchTests from tests/server-unit/StarterAndMatchTests.cs.
    use super::*;

    fn same(
        t1: &str,
        l1: Option<&str>,
        a1: Option<&str>,
        c1: Option<&str>,
        t2: &str,
        l2: Option<&str>,
        a2: Option<&str>,
    ) -> bool {
        ReleaseMatch::from(Some(t1), l1, a1, c1)
            .unwrap()
            .matches(&ReleaseMatch::from(Some(t2), l2, a2, None).unwrap())
    }

    #[test]
    fn the_same_release_on_another_store() {
        assert!(same(
            "Toxic Compilation 2025 V.1",
            None,
            Some("Various Artists"),
            None,
            "Toxic Compilation 2025, Vol. 1",
            Some("Toxic Records"),
            Some("Various Artists")
        ));
        assert!(same(
            "Terror Protocol EP",
            Some("Darker Sounds"),
            None,
            Some("DS054"),
            "DS054 - Terror Protocol EP",
            Some("Darker Sounds"),
            Some("Hefty")
        ));
        assert!(same(
            "x",
            Some("Erebos Records"),
            None,
            Some("ER031"),
            "ER31 Source Of Darkness",
            Some("Erebos Records"),
            None
        ));
    }

    #[test]
    fn not_the_same() {
        assert!(!same(
            "Feeding Generation Z",
            Some("Carnivor Records"),
            None,
            None,
            "Feeding Generation Z II",
            Some("Carnivor Records"),
            None
        ));
        assert!(!same(
            "Toxic Compilation 2025 V.1",
            None,
            None,
            None,
            "Toxic Compilation 2025 V.2",
            None,
            None
        ));
        assert!(!same("Elegies", None, None, None, "Elegies", None, None)); // too short without a label
        assert!(!same(
            "Terror Protocol EP",
            Some("Darker Sounds"),
            None,
            Some("DS054"),
            "DS055 - Terror Protocol EP",
            Some("Darker Sounds"),
            None
        ));
    }

    #[test]
    fn keys_match_dotnet() {
        // Each row as the C# ReleaseMatch.From gives it (run on .NET 10).
        for (title, key, catalog) in [
            ("DS054 ", "4", Some("DS5")),
            ("[CARN012] Feeding", "feeding", Some("CARN12")),
            (
                "DS054 - Terror Protocol EP",
                "terror protocol ep",
                Some("DS54"),
            ),
            (
                "ER31 Source Of Darkness",
                "source of darkness",
                Some("ER31"),
            ),
            (
                "Toxic Compilation 2025 V.1",
                "toxic compilation 2025 v 1",
                None,
            ),
            ("AB12", "ab12", None),
        ] {
            let m = ReleaseMatch::from(Some(title), None, None, None).unwrap();
            assert_eq!(
                (m.title_key.as_str(), m.catalog.as_deref()),
                (key, catalog),
                "{title}"
            );
        }
        assert!(ReleaseMatch::from(None, Some("L"), None, Some(" ")).is_none());
    }
}
