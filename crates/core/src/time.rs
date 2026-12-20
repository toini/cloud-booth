//! .NET's `DateTimeOffset` and `DateOnly` as `System.Text.Json` writes them.

use std::fmt;

use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, Timelike, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A point in time with the offset it was written in. Compares and orders by
/// the instant, like .NET's `DateTimeOffset`. JSON is
/// `2026-10-25T12:00:00+00:00`, with up to seven fraction digits when there are any.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DateTimeOffset(pub DateTime<FixedOffset>);

impl DateTimeOffset {
    /// `default(DateTimeOffset)`: 0001-01-01T00:00:00+00:00.
    #[must_use]
    pub fn min_value() -> Self {
        let start = NaiveDate::from_ymd_opt(1, 1, 1).and_then(|d| d.and_hms_opt(0, 0, 0));
        Self(
            start
                .map_or(DateTime::<Utc>::MIN_UTC, |n| n.and_utc())
                .fixed_offset(),
        )
    }

    /// `DateTimeOffset.UnixEpoch`.
    #[must_use]
    pub fn unix_epoch() -> Self {
        Self(DateTime::UNIX_EPOCH.fixed_offset())
    }

    /// A UTC instant from its parts; `None` for an impossible date or time.
    #[must_use]
    pub fn utc(
        year: i32,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
        second: u32,
    ) -> Option<Self> {
        let naive = NaiveDate::from_ymd_opt(year, month, day)?.and_hms_opt(hour, minute, second)?;
        Some(Self(naive.and_utc().fixed_offset()))
    }

    /// `AddSeconds`, saturating instead of throwing.
    #[must_use]
    pub fn add_seconds(self, seconds: i64) -> Self {
        Self(
            self.0
                .checked_add_signed(Duration::seconds(seconds))
                .unwrap_or(self.0),
        )
    }

    /// `AddMinutes`.
    #[must_use]
    pub fn add_minutes(self, minutes: i64) -> Self {
        self.add_seconds(minutes.saturating_mul(60))
    }

    /// The date in the value's own offset (`.Date` / `ToString("yyyy-MM-dd")`).
    #[must_use]
    pub fn date(&self) -> NaiveDate {
        self.0.date_naive()
    }

    /// Parses ISO 8601 with an offset or `Z`, as `System.Text.Json` reads it.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        DateTime::parse_from_rfc3339(s).ok().map(Self)
    }
}

impl Default for DateTimeOffset {
    fn default() -> Self {
        Self::min_value()
    }
}

impl fmt::Display for DateTimeOffset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let d = self.0;
        write!(
            f,
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            d.year(),
            d.month(),
            d.day(),
            d.hour(),
            d.minute(),
            d.second()
        )?;
        let ticks = d.nanosecond() % 1_000_000_000 / 100;
        if ticks > 0 {
            let fraction = format!("{ticks:07}");
            write!(f, ".{}", fraction.trim_end_matches('0'))?;
        }
        let offset = d.offset().local_minus_utc();
        let sign = if offset < 0 { '-' } else { '+' };
        let minutes = offset.unsigned_abs() / 60;
        write!(f, "{sign}{:02}:{:02}", minutes / 60, minutes % 60)
    }
}

impl fmt::Debug for DateTimeOffset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl Serialize for DateTimeOffset {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for DateTimeOffset {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s)
            .ok_or_else(|| serde::de::Error::custom(format!("not a DateTimeOffset: {s}")))
    }
}

/// `DateOnly.TryParseExact(value, "yyyy-MM-dd")`: exactly four, two and two digits.
#[must_use]
pub fn parse_iso_date(value: &str) -> Option<NaiveDate> {
    let b = value.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let year = digits(&b[0..4])?;
    let month = digits(&b[5..7])?;
    let day = digits(&b[8..10])?;
    NaiveDate::from_ymd_opt(i32::try_from(year).ok()?, month, day)
}

/// The value of a run of ASCII digits; `None` when any byte is not one.
pub(crate) fn digits(b: &[u8]) -> Option<u32> {
    if b.is_empty() || !b.iter().all(u8::is_ascii_digit) {
        return None;
    }
    b.iter().try_fold(0u32, |acc, &d| {
        acc.checked_mul(10)?.checked_add(u32::from(d - b'0'))
    })
}

/// `DateOnly.ToString("yyyy-MM-dd")`.
#[must_use]
pub fn format_iso_date(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

/// `DateOnly.DayNumber` differences.
#[must_use]
pub fn days_between(earlier: NaiveDate, later: NaiveDate) -> i64 {
    later.signed_duration_since(earlier).num_days()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_like_system_text_json() {
        let at = DateTimeOffset::utc(2026, 10, 25, 12, 0, 0);
        assert_eq!(
            at.map(|a| a.to_string()).as_deref(),
            Some("2026-10-25T12:00:00+00:00")
        );
        assert_eq!(
            DateTimeOffset::default().to_string(),
            "0001-01-01T00:00:00+00:00"
        );
        let fractional = DateTimeOffset::parse("2026-10-25T12:00:00.1230000+03:00");
        assert_eq!(
            fractional.map(|a| a.to_string()).as_deref(),
            Some("2026-10-25T12:00:00.123+03:00")
        );
    }

    #[test]
    fn round_trips_and_orders_by_instant() {
        let a = DateTimeOffset::parse("2026-10-25T12:00:00+03:00");
        let b = DateTimeOffset::parse("2026-10-25T10:00:00Z");
        assert!(a < b);
        let json = serde_json::to_string(&DateTimeOffset::default()).ok();
        assert_eq!(json.as_deref(), Some("\"0001-01-01T00:00:00+00:00\""));
        let back: Option<DateTimeOffset> = json.and_then(|j| serde_json::from_str(&j).ok());
        assert_eq!(back, Some(DateTimeOffset::default()));
    }

    #[test]
    fn iso_dates_are_strict() {
        assert!(parse_iso_date("2026-10-25").is_some());
        assert!(parse_iso_date("2026-1-25").is_none());
        assert!(parse_iso_date("2026-02-30").is_none());
        assert!(parse_iso_date("+2026-10-2").is_none());
    }
}
