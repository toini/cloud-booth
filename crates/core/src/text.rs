//! .NET string semantics the ported code relies on: UTF-16 lengths, invariant
//! casing, ordinal-ignore-case comparison, `Uri.EscapeDataString`, banker's
//! rounding and the `0.#` number format.

use std::cmp::Ordering;
use std::sync::OnceLock;

/// A regex compiled on first use. Every pattern is a literal in this crate, and
/// each module's tests run every one of its patterns.
pub(crate) struct Re {
    pattern: &'static str,
    cell: OnceLock<regex::Regex>,
}

impl Re {
    pub(crate) const fn new(pattern: &'static str) -> Self {
        Self {
            pattern,
            cell: OnceLock::new(),
        }
    }

    pub(crate) fn get(&self) -> &regex::Regex {
        self.cell.get_or_init(|| compile(self.pattern))
    }
}

#[allow(clippy::expect_used)] // a literal pattern; the tests compile every one
fn compile(pattern: &str) -> regex::Regex {
    regex::Regex::new(pattern).expect("static regex compiles")
}

/// `string.Length`: UTF-16 code units.
pub(crate) fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `char.IsWhiteSpace` and `\s`: the Unicode White_Space set, which is what Rust's `char::is_whitespace` uses.
pub(crate) fn is_null_or_white_space(s: Option<&str>) -> bool {
    s.is_none_or(|s| s.chars().all(char::is_whitespace))
}

fn simple_lower(c: char) -> char {
    let mut it = c.to_lowercase();
    match (it.next(), it.next()) {
        (Some(l), None) => l,
        _ => c,
    }
}

fn simple_upper(c: char) -> char {
    let mut it = c.to_uppercase();
    match (it.next(), it.next()) {
        (Some(u), None) => u,
        _ => c,
    }
}

/// `ToLowerInvariant`: one char to one char, no context rules (no final sigma).
pub(crate) fn lower_invariant(s: &str) -> String {
    s.chars().map(simple_lower).collect()
}

/// `ToUpperInvariant`.
pub(crate) fn upper_invariant(s: &str) -> String {
    s.chars().map(simple_upper).collect()
}

/// `StringComparer.OrdinalIgnoreCase` equality.
pub(crate) fn eq_ignore_case(a: &str, b: &str) -> bool {
    a.chars().map(simple_upper).eq(b.chars().map(simple_upper))
}

/// `StringComparer.OrdinalIgnoreCase` ordering.
pub(crate) fn cmp_ignore_case(a: &str, b: &str) -> Ordering {
    a.chars().map(simple_upper).cmp(b.chars().map(simple_upper))
}

/// `Contains(needle, StringComparison.OrdinalIgnoreCase)`.
pub(crate) fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    upper_invariant(haystack).contains(&upper_invariant(needle))
}

/// `Uri.EscapeDataString`: everything but RFC 3986's unreserved characters, as UTF-8 percent escapes.
pub(crate) fn escape_data_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `Comparer<double>.Default`, as LINQ's `OrderBy` uses it: NaN sorts before everything.
pub(crate) fn cmp_f64(a: f64, b: f64) -> Ordering {
    match (a.is_nan(), b.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
    }
}

/// `Math.Round(value, digits)`: half to even.
pub(crate) fn round_half_even(value: f64, digits: i32) -> f64 {
    let scale = 10f64.powi(digits);
    (value * scale).round_ties_even() / scale
}

/// The custom format `0.#`: at most one decimal, rounded half away from zero on
/// the exact binary value, as .NET Core 3.0+ formats it.
pub(crate) fn format_0_hash(value: f64) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    let negative = value < 0.0;
    // A double's exact decimal expansion has at most 1074 fractional digits.
    let exact = format!("{:.1100}", value.abs());
    let (int_part, frac) = exact.split_once('.').unwrap_or((exact.as_str(), ""));
    let mut digits: Vec<u8> = int_part
        .bytes()
        .chain(frac.bytes().take(1))
        .map(|b| b - b'0')
        .collect();
    let round_up = frac.as_bytes().get(1).is_some_and(|&b| b >= b'5');
    if round_up {
        let mut i = digits.len();
        loop {
            if i == 0 {
                digits.insert(0, 1);
                break;
            }
            i -= 1;
            if digits[i] == 9 {
                digits[i] = 0;
            } else {
                digits[i] += 1;
                break;
            }
        }
    }
    let (int_digits, tenth) = digits.split_at(digits.len() - 1);
    let mut out: String = int_digits.iter().map(|d| char::from(b'0' + d)).collect();
    if tenth[0] != 0 {
        out.push('.');
        out.push(char::from(b'0' + tenth[0]));
    }
    // .NET keeps the sign of a negative value that rounds to zero: -0.04 is "-0".
    if negative {
        out.insert(0, '-');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_0_hash_rounds_half_away_from_zero() {
        // Each pair as .NET 10 formats it with "0.#".
        for (value, expected) in [
            (2.25, "2.3"),
            (2.0, "2"),
            (0.04, "0"),
            (9.96, "10"),
            (6.857, "6.9"),
            (0.5, "0.5"),
            (-1.25, "-1.3"),
            (123.45, "123.5"),
            (0.8, "0.8"),
            (2.35, "2.4"),
            (0.05, "0.1"),
            (-0.04, "-0"),
        ] {
            assert_eq!(format_0_hash(value), expected, "{value}");
        }
    }

    #[test]
    fn escape_data_string_keeps_only_unreserved() {
        assert_eq!(
            escape_data_string("Raveen Buried Tech"),
            "Raveen%20Buried%20Tech"
        );
        assert_eq!(escape_data_string("a&b/é~"), "a%26b%2F%C3%A9~");
    }

    #[test]
    fn round_half_even_is_bankers() {
        assert!((round_half_even(2.5, 0) - 2.0).abs() < 1e-12);
        assert!((round_half_even(3.5, 0) - 4.0).abs() < 1e-12);
        assert!((round_half_even(0.125, 2) - 0.12).abs() < 1e-12);
        assert!((round_half_even(10.0, 2) - 10.0).abs() < 1e-12);
    }

    #[test]
    fn ignore_case_helpers() {
        assert!(eq_ignore_case("Bandcamp", "BANDCAMP"));
        assert_eq!(cmp_ignore_case("abc", "ABD"), Ordering::Less);
        assert!(contains_ignore_case(
            "Salceanu Share / EMBED",
            "share / embed"
        ));
        assert_eq!(utf16_len("Säkkijärvi"), 10);
        assert_eq!(lower_invariant("ΣΑΣ"), "σασ");
    }
}
