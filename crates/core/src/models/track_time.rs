//! `TrackTime`: lengths and positions as m:ss, or h:mm:ss past an hour.

const TICKS_PER_SECOND: f64 = 10_000_000.0;

/// A playback position. Unlike a length, zero is a real value here (the start
/// of the track), so it reads 0:00 rather than "unknown".
#[must_use]
pub fn position(seconds: f64) -> String {
    let formatted = format(if seconds <= 0.0 { None } else { Some(seconds) });
    if formatted == "—" {
        "0:00".to_owned()
    } else {
        formatted
    }
}

/// A track length as m:ss (or h:mm:ss past an hour); "—" when unknown.
#[must_use]
pub fn format(seconds: Option<f64>) -> String {
    let Some(s) = seconds.filter(|s| *s > 0.0 && s.is_finite()) else {
        return "—".to_owned();
    };
    // TimeSpan.FromSeconds(double) truncates to whole ticks, and its components truncate.
    #[allow(clippy::cast_possible_truncation)]
    let ticks = (s * TICKS_PER_SECOND) as i64;
    let total_seconds = ticks / 10_000_000;
    let hours = total_seconds / 3600;
    let minutes = total_seconds / 60 % 60;
    let secs = total_seconds % 60;
    if hours >= 1 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_track_time() {
        for (seconds, expected) in [
            (None, "—"),
            (Some(0.0), "—"),
            (Some(-3.0), "—"),
            (Some(59.99), "0:59"),
            (Some(245.5), "4:05"),
            (Some(3600.0), "1:00:00"),
            (Some(7451.0), "2:04:11"),
        ] {
            assert_eq!(format(seconds), expected);
        }
        assert_eq!(position(0.0), "0:00");
        assert_eq!(position(0.5), "0:00");
        assert_eq!(position(120.0), "2:00");
    }
}
