//! Traktor's beatgrid: a tempo (`TEMPO BPM` in the NML) and an anchor, the start of the grid cue (`CUE_V2 TYPE="4"`),
//! which sits on a downbeat. Beats are equally spaced on both sides of the anchor.

/// A constant-tempo beatgrid, in track seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Beatgrid {
    bpm: f64,
    anchor: f64,
}

impl Beatgrid {
    /// A grid with `bpm` beats per minute and a beat at `anchor` seconds. `None` for a tempo that is not a positive,
    /// finite number (Traktor writes no `TEMPO` for an unanalysed track).
    #[must_use]
    pub fn new(bpm: f64, anchor: f64) -> Option<Self> {
        (bpm.is_finite() && bpm > 0.0 && anchor.is_finite()).then_some(Self { bpm, anchor })
    }

    /// From the NML: `TEMPO BPM` and the grid cue's `START` in milliseconds. A track with a tempo but no grid cue
    /// gets its anchor at 0.
    #[must_use]
    pub fn from_traktor(bpm: Option<f64>, grid_cue_start_ms: Option<f64>) -> Option<Self> {
        Self::new(bpm?, grid_cue_start_ms.unwrap_or(0.0) / 1000.0)
    }

    #[must_use]
    pub fn bpm(&self) -> f64 {
        self.bpm
    }

    #[must_use]
    pub fn anchor(&self) -> f64 {
        self.anchor
    }

    /// One beat, in track seconds.
    #[must_use]
    pub fn beat_length(&self) -> f64 {
        60.0 / self.bpm
    }

    /// The beat number at `t` seconds, fractional: 0 at the anchor, negative before it.
    #[must_use]
    pub fn beat_at(&self, t: f64) -> f64 {
        (t - self.anchor) / self.beat_length()
    }

    /// The time of beat `beat`, which may be fractional.
    #[must_use]
    pub fn time_of(&self, beat: f64) -> f64 {
        self.anchor + beat * self.beat_length()
    }

    /// The nearest beat to `t`.
    #[must_use]
    pub fn nearest_beat(&self, t: f64) -> f64 {
        self.time_of(self.beat_at(t).round())
    }

    /// The last beat at or before `t`. A time within a millisecond after a beat counts as on it.
    #[must_use]
    pub fn beat_at_or_before(&self, t: f64) -> f64 {
        self.time_of((self.beat_at(t) + self.epsilon_beats()).floor())
    }

    /// The first beat at or after `t`. A time within a millisecond before a beat counts as on it.
    #[must_use]
    pub fn beat_at_or_after(&self, t: f64) -> f64 {
        self.time_of((self.beat_at(t) - self.epsilon_beats()).ceil())
    }

    /// Where `t` falls within its beat, in `[0, 1)`.
    #[must_use]
    pub fn phase(&self, t: f64) -> f64 {
        self.beat_at(t).rem_euclid(1.0)
    }

    fn epsilon_beats(&self) -> f64 {
        0.001 / self.beat_length()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn rejects_a_missing_or_nonsense_tempo() {
        assert!(Beatgrid::new(0.0, 0.0).is_none());
        assert!(Beatgrid::new(-120.0, 0.0).is_none());
        assert!(Beatgrid::new(f64::NAN, 0.0).is_none());
        assert!(Beatgrid::from_traktor(None, Some(100.0)).is_none());
    }

    #[test]
    fn reads_traktor_units() {
        let g = Beatgrid::from_traktor(Some(128.0), Some(250.0)).unwrap();
        assert!(close(g.anchor(), 0.25));
        assert!(close(g.beat_length(), 60.0 / 128.0));
        assert!(close(
            Beatgrid::from_traktor(Some(128.0), None).unwrap().anchor(),
            0.0
        ));
    }

    #[test]
    fn snaps_to_beats_on_both_sides_of_the_anchor() {
        // 120 BPM: a beat every 0.5 s, anchored at 1.1 s, so beats at 0.1, 0.6, 1.1, 1.6, ...
        let g = Beatgrid::new(120.0, 1.1).unwrap();
        let cases = [
            // (t, nearest, at_or_before, at_or_after)
            (1.1, 1.1, 1.1, 1.1),
            (1.3, 1.1, 1.1, 1.6),
            (1.4, 1.6, 1.1, 1.6),
            (0.3, 0.1, 0.1, 0.6),
            (0.6004, 0.6, 0.6, 0.6),
            (1.5996, 1.6, 1.6, 1.6),
        ];
        for (t, nearest, before, after) in cases {
            assert!(close(g.nearest_beat(t), nearest), "nearest {t}");
            assert!(close(g.beat_at_or_before(t), before), "before {t}");
            assert!(close(g.beat_at_or_after(t), after), "after {t}");
        }
    }

    #[test]
    fn phase_is_the_position_within_the_beat() {
        let g = Beatgrid::new(120.0, 0.0).unwrap();
        assert!(close(g.phase(0.25), 0.5));
        assert!(close(g.phase(-0.25), 0.5));
        assert!(close(g.phase(1.0), 0.0));
    }
}
