//! `TrackDate`: Traktor writes IMPORT_DATE unpadded ("2023/3/12", "2023/10/10").
//! Sorting those as strings puts October before March, so every use goes through a real date.

use chrono::NaiveDate;

use crate::time::digits;

/// `DateOnly.TryParseExact(value, ["yyyy/M/d", "yyyy/MM/dd"])`.
#[must_use]
pub fn parse(traktor_date: Option<&str>) -> Option<NaiveDate> {
    let mut parts = traktor_date?.split('/');
    let (y, m, d) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some()
        || y.len() != 4
        || !(1..=2).contains(&m.len())
        || !(1..=2).contains(&d.len())
    {
        return None;
    }
    NaiveDate::from_ymd_opt(
        i32::try_from(digits(y.as_bytes())?).ok()?,
        digits(m.as_bytes())?,
        digits(d.as_bytes())?,
    )
}

/// ISO form, unambiguous and column-aligned; "—" when there is no date.
#[must_use]
pub fn format(traktor_date: Option<&str>) -> String {
    parse(traktor_date).map_or_else(|| "—".to_owned(), crate::time::format_iso_date)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_unpadded_traktor_dates() {
        for (input, expected) in [
            (Some("2023/3/12"), "2023-03-12"),
            (Some("2023/10/10"), "2023-10-10"),
            (Some("2023/03/02"), "2023-03-02"),
            (Some("2023/13/1"), "—"),
            (Some("23/3/12"), "—"),
            (Some("2023-3-12"), "—"),
            (Some(" 2023/3/12"), "—"),
            (None, "—"),
        ] {
            assert_eq!(format(input), expected, "{input:?}");
        }
    }
}
