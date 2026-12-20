//! `Names`: name handling for track discovery (ADR 20261025-54 §3.1, §6.2):
//! splitting "A & B" into artists, the stop list, and the normalised keys that
//! match a store's "obwigszyh - 1616 (Original Mix)" to the collection's
//! "Obwigszyh", "1616 (Original Mix)".

use std::collections::BTreeSet;

use unicode_normalization::UnicodeNormalization;
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

use crate::text::{Re, contains_ignore_case, eq_ignore_case, is_null_or_white_space};

static ARTIST_SEPARATORS: Re =
    Re::new(r"(?i)\s*(?:,|&|\bfeat\.?\s|\bft\.?\s|\bfeaturing\s|\bvs\.?\s|\sx\s)\s*");
static FEAT_IN_BRACKETS: Re = Re::new(r"(?i)[\(\[]\s*(?:feat\.?|ft\.?|featuring)\s[^\)\]]*[\)\]]");
static FEAT_TAIL: Re = Re::new(r"(?i)\s(?:feat\.?|ft\.?|featuring)\s.*$");
static ORIGINAL_MIX: Re = Re::new(r"(?i)[\(\[]\s*original\s+mix\s*[\)\]]|\boriginal\s+mix\b");

const STOP_NAMES: [&str; 10] = [
    "various artists",
    "various",
    "va",
    "v a",
    "nn",
    "n n",
    "unknown",
    "unknown artist",
    "distrokid",
    "",
];

/// `char.IsLetterOrDigit`: the letter categories and decimal digits, nothing else.
fn is_letter_or_digit(c: char) -> bool {
    matches!(
        c.general_category(),
        GeneralCategory::UppercaseLetter
            | GeneralCategory::LowercaseLetter
            | GeneralCategory::TitlecaseLetter
            | GeneralCategory::ModifierLetter
            | GeneralCategory::OtherLetter
            | GeneralCategory::DecimalNumber
    )
}

/// Lower case, accents folded, "&" as "and", punctuation dropped, spaces collapsed.
#[must_use]
pub fn normalize(s: Option<&str>) -> String {
    let Some(s) = s.filter(|s| !is_null_or_white_space(Some(s))) else {
        return String::new();
    };
    let decomposed: String = s.replace('&', " and ").nfd().collect();
    let mut out = String::with_capacity(decomposed.len());
    for ch in decomposed.chars() {
        if ch.general_category() == GeneralCategory::NonspacingMark {
            continue;
        }
        if is_letter_or_digit(ch) {
            out.extend(ch.to_lowercase().take(1));
        } else {
            out.push(' ');
        }
    }
    out.split(' ')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// "A & B feat. C" is A, B, C. Stop-listed names are dropped, and so is a
/// second spelling of a name already listed.
#[must_use]
pub fn split_artists(artist: Option<&str>) -> Vec<String> {
    let Some(artist) = artist.filter(|a| !is_null_or_white_space(Some(a))) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for a in ARTIST_SEPARATORS.get().split(artist).map(str::trim) {
        if a.is_empty() || is_stop_name(Some(a)) || out.iter().any(|o| eq_ignore_case(o, a)) {
            continue;
        }
        out.push(a.to_owned());
    }
    out
}

/// Never a seed: placeholders, distributors, Traktor separator rows, and store
/// pages pasted into a field (one collection track's artist holds one).
#[must_use]
pub fn is_stop_name(name: Option<&str>) -> bool {
    let Some(name) = name else { return true };
    if name.contains('\n') || contains_ignore_case(name, "Share / Embed") {
        return true;
    }
    if name
        .trim()
        .chars()
        .all(|c| matches!(c, '=' | '-' | '_' | '*' | ' '))
    {
        return true;
    }
    STOP_NAMES.contains(&normalize(Some(name)).as_str())
}

/// A title for matching: "(Original Mix)" and featured artists dropped, other mix names kept.
#[must_use]
pub fn title_key(title: Option<&str>) -> String {
    let Some(title) = title.filter(|t| !is_null_or_white_space(Some(t))) else {
        return String::new();
    };
    let t = FEAT_IN_BRACKETS.get().replace_all(title, " ");
    let t = ORIGINAL_MIX.get().replace_all(&t, " ");
    let t = FEAT_TAIL.get().replace_all(&t, " ");
    normalize(Some(&t))
}

/// The artists of a credit, normalised, for overlap tests.
#[must_use]
pub fn artist_keys(artist: Option<&str>) -> BTreeSet<String> {
    split_artists(artist)
        .iter()
        .map(|a| normalize(Some(a)))
        .filter(|a| !a.is_empty())
        .collect()
}

/// A label or artist name as a seed key: "Carnivor Records" is "carnivor records".
#[must_use]
pub fn entity_key(name: Option<&str>) -> String {
    normalize(name)
}

/// A guess at a Bandcamp subdomain: "Carnivor Records" is "carnivorrecords". Only ever tried on Toni's click.
#[must_use]
pub fn bandcamp_slug_guess(name: &str) -> String {
    normalize(Some(name)).replace(' ', "")
}

#[cfg(test)]
mod tests {
    //! NamesTests from tests/server-unit/DiscoverLogicTests.cs, plus cases checked against .NET 10.
    use super::*;

    #[test]
    fn normalize() {
        for (input, expected) in [
            ("Obwigszyh", "obwigszyh"),
            ("DSSLV & T Y", "dsslv and t y"),
            ("Café  Noir!", "cafe noir"),
            // Checked against .NET 10: only letters and decimal digits survive.
            ("x²y", "x y"),
            ("Ⅻ roman", "roman"),
            ("ǅungla", "ǆungla"),
            ("日本語 テスト", "日本語 テスト"),
            ("İstanbul", "istanbul"),
            ("नमस्ते", "नमसत"),
        ] {
            assert_eq!(super::normalize(Some(input)), expected, "{input}");
        }
        assert_eq!(super::normalize(None), "");
        assert_eq!(super::normalize(Some("  ")), "");
    }

    #[test]
    fn split_artists_and_drop_the_stop_list() {
        assert_eq!(
            split_artists(Some("Kristonov & Strasse Killer")),
            ["Kristonov", "Strasse Killer"]
        );
        assert_eq!(
            split_artists(Some("BIJOU feat. Tony Watts")),
            ["BIJOU", "Tony Watts"]
        );
        assert!(split_artists(Some("Various Artists")).is_empty());
        assert!(split_artists(Some("NN")).is_empty());
        assert!(split_artists(Some("==============")).is_empty());
        assert!(is_stop_name(Some(
            "Salceanu\n\n Share / Embed  You own this"
        )));
        assert!(is_stop_name(Some("DistroKid")));
        assert!(!is_stop_name(Some("Hefty")));
        assert_eq!(
            split_artists(Some("A & B feat. C vs D x E, F ft G")),
            ["A", "B", "C", "D", "E", "F", "G"]
        );
        assert_eq!(split_artists(Some("Hefty & HEFTY")), ["Hefty"]);
    }

    #[test]
    fn title_key() {
        for (title, expected) in [
            ("1616 (Original Mix)", "1616"),
            ("1616", "1616"),
            (
                "Rockstar (feat. Tony Watts) (BADVOID_Remix)",
                "rockstar badvoid remix",
            ),
            ("Burnt Side - Original Mix", "burnt side"),
            ("Track ft. Someone Else", "track"),
        ] {
            assert_eq!(super::title_key(Some(title)), expected);
        }
    }

    #[test]
    fn keys_and_slugs() {
        assert_eq!(entity_key(Some("Carnivor Records")), "carnivor records");
        assert_eq!(bandcamp_slug_guess("Carnivor Records"), "carnivorrecords");
        assert_eq!(
            artist_keys(Some("Vahati & Creepy Deep"))
                .into_iter()
                .collect::<Vec<_>>(),
            ["creepy deep", "vahati"]
        );
    }
}
