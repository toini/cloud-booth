//! Drive `files.list` queries shared by the pages and the media service.

/// Years a listing is split at. Files keep their own dates when they are synced, so a collection spreads over them.
const SPLIT_YEARS: [u16; 9] = [2012, 2015, 2017, 2019, 2021, 2023, 2024, 2025, 2026];

/// `query`, split into parts that together list every file exactly once. A listing's pages can only be read in order,
/// each with the token of the one before; the parts can be read at the same time.
#[must_use]
pub fn split_by_date(query: &str) -> Vec<String> {
    let at = |year: u16| format!("'{year}-01-01T00:00:00Z'");
    let mut parts = vec![format!("{query} and modifiedTime < {}", at(SPLIT_YEARS[0]))];
    parts.extend(SPLIT_YEARS.windows(2).map(|y| {
        format!(
            "{query} and modifiedTime >= {} and modifiedTime < {}",
            at(y[0]),
            at(y[1])
        )
    }));
    parts.push(format!(
        "{query} and modifiedTime >= {}",
        at(SPLIT_YEARS[SPLIT_YEARS.len() - 1])
    ));
    parts
}

/// Whether a refusal asks for a slower pace. Drive says so with a 429, or with a 403 that names a rate limit; any
/// other 403 is about access.
#[must_use]
pub fn is_rate_limit(status: u16, body: &str) -> bool {
    status == 429 || (status == 403 && body.to_ascii_lowercase().contains("ratelimitexceeded"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parts_meet_without_a_gap_or_an_overlap() {
        let parts = split_by_date("trashed = false");
        assert_eq!(parts.len(), SPLIT_YEARS.len() + 1);
        assert_eq!(
            parts[0],
            "trashed = false and modifiedTime < '2012-01-01T00:00:00Z'"
        );
        for pair in parts.windows(2) {
            let end = pair[0].rsplit_once("< ").map(|p| p.1);
            let start = pair[1]
                .split_once(">= ")
                .and_then(|p| p.1.split(" and ").next());
            assert_eq!(end, start);
        }
        assert!(parts.last().is_some_and(|p| !p.contains('<')));
    }

    #[test]
    fn only_a_rate_limit_is_worth_waiting_for() {
        let limited = r#"{"error":{"errors":[{"reason":"userRateLimitExceeded"}]}}"#;
        assert!(is_rate_limit(403, limited));
        assert!(is_rate_limit(429, ""));
        assert!(!is_rate_limit(
            403,
            r#"{"reason":"insufficientPermissions"}"#
        ));
        assert!(!is_rate_limit(401, limited));
    }
}
