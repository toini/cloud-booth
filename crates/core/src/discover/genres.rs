//! `Genres`: Toni's four genres, by the Traktor folder that holds their playlists (ADR 20261025-54).

pub const ALL: [&str; 4] = ["Z", "H", "P", "C"];

#[must_use]
pub fn name(genre: &str) -> &str {
    match genre {
        "Z" => "Dark prog",
        "H" => "Hard techno",
        "P" => "Psytrance",
        "C" => "Dark tek chillout",
        other => other,
    }
}

#[must_use]
pub fn is_genre(folder: Option<&str>) -> bool {
    folder.is_some_and(|f| ALL.contains(&f))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_membership() {
        assert_eq!(name("P"), "Psytrance");
        assert_eq!(name("X"), "X");
        assert!(is_genre(Some("H")));
        assert!(!is_genre(Some("h")));
        assert!(!is_genre(None));
    }
}
