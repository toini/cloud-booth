//! `SetName`: reduces a recording filename or a playlist name to the set it
//! belongs to, so a recording can be matched to the playlists built for it.
//!
//! Two naming conventions coexist and need opposite handling: a gig is
//! `2025-04-19 Golgatan farssi` (the date is the identity, keep it), while a
//! numbered set is `Z15.2 2023-04-15`, where the trailing date is only when it
//! was played and the code is the identity. Against the real collection this
//! resolves about 81% of recordings; the rest are left for the user to pick.

use crate::text::{Re, lower_invariant};

static EXTENSION: Re = Re::new(r"(?i)\.(wav|mp3|m4a|flac|aiff?)$");

// Suffixes that mark a variant of the same set rather than a different set.
static VARIANT_SUFFIX: Re = Re::new(concat!(
    r"(?i)[\s._-]*(rec\d*|raw|orig|mastered|edit\d*|poista|prep\w*|treeni|level\d|karsittu",
    r"|reordered|lyhennetty|preparation[\w-]*|bak\s*\d*|all|gig|bileet|v\d+|\(\d+\)",
    r"|liian\s+lyhyt|gain\+limiter.*|no\s+levels|\d+h\d+m\d+)\s*$",
));

static LEADING_DATE: Re = Re::new(r"^\d{4}-\d{2}-\d{2}");
static TRAILING_DATE: Re = Re::new(r"[\s._-]+\d{4}-\d{1,2}-\d{1,2}\s*$");
static TRAILING_YEAR: Re = Re::new(r"[\s._-]+\d{4}\s*$");
static TRAILING_INDEX: Re = Re::new(r"[\s._-]*-\d+\s*$");
static NON_ALPHANUMERIC: Re = Re::new(r"[^a-z0-9]");
static RECORDED: Re = Re::new(r"(?i)\.rec\d*$");

/// The set a name belongs to, variants and (unless the name starts with a date) trailing dates stripped.
#[must_use]
pub fn base(name: &str) -> String {
    let mut s = EXTENSION.get().replace_all(name, "").into_owned();
    // A leading date IS the set's identity, so nothing trailing may be read as "the date" and stripped.
    let date_led = LEADING_DATE.get().is_match(&s);

    loop {
        let previous = s.clone();
        s = VARIANT_SUFFIX.get().replace_all(&s, "").into_owned();
        if !date_led {
            s = TRAILING_DATE.get().replace_all(&s, "").into_owned();
            s = TRAILING_YEAR.get().replace_all(&s, "").into_owned();
            s = TRAILING_INDEX.get().replace_all(&s, "").into_owned();
        }
        if previous == s {
            break;
        }
    }

    s.trim_matches([' ', '-', '.', '_']).to_owned()
}

/// The base as a comparison key: lower case, letters and digits only.
#[must_use]
pub fn key(name: &str) -> String {
    NON_ALPHANUMERIC
        .get()
        .replace_all(&lower_invariant(&base(name)), "")
        .into_owned()
}

/// A ".rec" playlist is the order actually played, so it ranks first.
#[must_use]
pub fn is_recorded(playlist_name: &str) -> bool {
    RECORDED.get().is_match(playlist_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_and_key_match_dotnet() {
        // Each row as the C# SetName gives it (run on .NET 10). A trailing "-3"
        // reads as an index, so "Z11-3" and its recordings all key as "z11".
        for (name, expected_base, expected_key) in [
            ("Z11-3 2021-09-17.mp3", "Z11", "z11"),
            ("Z11-3", "Z11", "z11"),
            ("Z11-3.rec", "Z11", "z11"),
            ("Z15.2 2023-04-15", "Z15.2", "z152"),
            (
                "2025-04-19 Golgatan farssi",
                "2025-04-19 Golgatan farssi",
                "20250419golgatanfarssi",
            ),
            (
                "2025-04-19 Golgatan farssi rec2.wav",
                "2025-04-19 Golgatan farssi",
                "20250419golgatanfarssi",
            ),
            (
                "H15 2023 Darker Sounds",
                "H15 2023 Darker Sounds",
                "h152023darkersounds",
            ),
            ("H15 2023", "H15", "h15"),
            ("C4 2026-08-16.wav", "C4", "c4"),
            (
                "C4 2025 Dark Tek Chillout",
                "C4 2025 Dark Tek Chillout",
                "c42025darktekchillout",
            ),
            ("P7 prep v2 (3)", "P7", "p7"),
            ("Set gain+limiter 2", "Set", "set"),
            ("Set 1h20m33", "Set", "set"),
            ("Set liian lyhyt", "Set", "set"),
            ("Set-4", "Set", "set"),
        ] {
            assert_eq!(base(name), expected_base, "{name}");
            assert_eq!(key(name), expected_key, "{name}");
        }
    }

    #[test]
    fn recorded() {
        assert!(is_recorded("Z11-3.rec"));
        assert!(is_recorded("Z11-3.REC2"));
        assert!(!is_recorded("Z11-3 recorded"));
    }
}
