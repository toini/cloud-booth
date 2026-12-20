//! `CueMarkers` and `GigPreview` (ADR 20261018-47): Traktor's cues as the
//! waveform draws them, and where gig preview plays a track from and to.
//!
//! [`CueMarker`] and [`PreviewRange`] go to `waveform.js`, so they serialise as
//! Blazor's JS interop does: camelCase, nulls written.

use serde::{Deserialize, Serialize};

use super::track_time;
use crate::nml::{CuePoint, CuePointType, Track};
use crate::text::{format_0_hash, is_null_or_white_space};

/// One cue as the waveform draws it. Times are seconds; `end` is set only for
/// loops, which are drawn as a region rather than a line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CueMarker {
    pub start: f64,
    pub end: Option<f64>,
    pub kind: String,
    pub label: Option<String>,
}

/// Traktor writes these as the name of a cue nobody named, so showing them
/// would put the same word on every marker.
const PLACEHOLDER_NAMES: [&str; 2] = ["n.n.", "AutoGrid"];

/// Turns CUE_V2 entries into markers. The grid anchor (TYPE 4) sits on the first
/// beat of every analysed track and says nothing a listener needs, so it is left out.
#[must_use]
pub fn markers_for(track: Option<&Track>) -> Vec<CueMarker> {
    let Some(track) = track else {
        return Vec::new();
    };
    track
        .cue_points
        .iter()
        .filter_map(|cue| {
            let kind = match cue.kind {
                CuePointType::Cue => "cue",
                CuePointType::FadeIn | CuePointType::FadeOut => "fade",
                CuePointType::Load => "load",
                CuePointType::Loop => "loop",
                _ => return None,
            };
            let start = cue.start / 1000.0;
            let end = match cue.length {
                Some(len) if kind == "loop" && len > 0.0 => Some(start + len / 1000.0),
                _ => None,
            };
            Some(CueMarker {
                start,
                end,
                kind: kind.to_owned(),
                label: label_for(cue, track.bpm),
            })
        })
        .collect()
}

fn label_for(cue: &CuePoint, bpm: Option<f32>) -> Option<String> {
    let mut parts = Vec::new();
    if cue.hotcue >= 0 {
        parts.push((i64::from(cue.hotcue) + 1).to_string());
    }
    if let Some(name) = cue.name.as_deref()
        && !is_null_or_white_space(Some(name))
        && !PLACEHOLDER_NAMES
            .iter()
            .any(|p| crate::text::eq_ignore_case(p, name))
    {
        parts.push(name.to_owned());
    }
    if cue.kind == CuePointType::Loop
        && let Some(len) = cue.length.filter(|l| *l > 0.0)
    {
        parts.push(loop_length(len, bpm));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

/// A loop's length the way a DJ reads it: in beats when the tempo is known.
#[must_use]
pub fn loop_length(length_ms: f64, bpm: Option<f32>) -> String {
    if let Some(bpm) = bpm.filter(|b| *b > 0.0) {
        let beats = length_ms / 1000.0 * f64::from(bpm) / 60.0;
        let rounded = beats.round_ties_even();
        return if (beats - rounded).abs() < 0.05 {
            #[allow(clippy::float_cmp)] // `rounded == 1` in the C#
            let unit = if rounded == 1.0 { "beat" } else { "beats" };
            format!("{} {unit}", format_0_hash(rounded))
        } else {
            format!("{} beats", format_0_hash(beats))
        };
    }
    format!("{} s", format_0_hash(length_ms / 1000.0))
}

/// Where gig preview plays a track from and to, plus why when a default applied.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewRange {
    pub start: f64,
    pub end: Option<f64>,
    pub note: Option<String>,
}

impl PreviewRange {
    /// "2:00 → end · entrance loop ignored — to end".
    #[must_use]
    pub fn describe(&self) -> String {
        let end = self
            .end
            .map_or_else(|| "end".to_owned(), track_time::position);
        let note = self
            .note
            .as_ref()
            .map_or_else(String::new, |n| format!(" · {n}"));
        format!("{} → {end}{note}", track_time::position(self.start))
    }
}

/// A loop that starts less than this many seconds after the preview start, or
/// that overlaps the start, is where Toni mixes the track in (an entrance loop),
/// so it never ends the preview. A loop starting exactly this far after the
/// start already counts as an exit loop.
pub const ENTRANCE_LOOP_WINDOW_SECONDS: f64 = 30.0;

/// The gig-preview rule from ADR 20261018-47 §4: start at the earliest load cue,
/// stop at the end of the exit loop that ends latest, with defaults for the
/// cases a real collection is full of.
#[must_use]
pub fn preview_range(track: Option<&Track>, duration_seconds: f64) -> PreviewRange {
    let cues: &[CuePoint] = track.map_or(&[], |t| t.cue_points.as_slice());

    // Earliest, not the first in the file: 43 tracks in a real collection carry
    // more than one load marker. LINQ's Min returns NaN if any value is NaN.
    let load = cues
        .iter()
        .filter(|c| c.kind == CuePointType::Load)
        .map(|c| c.start / 1000.0)
        .fold(None, |min: Option<f64>, s| match min {
            Some(m) if m.is_nan() || m <= s => Some(m),
            _ => Some(s),
        })
        .unwrap_or(f64::NAN);
    let has_load = !load.is_nan();
    // No load marker: Traktor itself loads such a track at 0.
    let mut start = if has_load { load } else { 0.0 };
    if duration_seconds > 0.0 && start >= duration_seconds {
        start = 0.0;
    }

    let loops: Vec<(f64, f64)> = cues
        .iter()
        .filter_map(|c| match c.length {
            Some(len) if c.kind == CuePointType::Loop && len > 0.0 => {
                Some((c.start / 1000.0, (c.start + len) / 1000.0))
            }
            _ => None,
        })
        .collect();

    // Exit loops start at least the window after the start. Everything else
    // either overlaps the start or starts just after it (an entrance loop), or
    // ends at or before it (almost certainly stale).
    let exit_loops: Vec<&(f64, f64)> = loops
        .iter()
        .filter(|l| l.0 - start >= ENTRANCE_LOOP_WINDOW_SECONDS)
        .collect();
    let has_entrance = loops
        .iter()
        .any(|l| l.0 - start < ENTRANCE_LOOP_WINDOW_SECONDS && l.1 > start);

    let start_note = if has_load { None } else { Some("no load cue") };
    let entrance_note = if has_entrance {
        Some("entrance loop ignored")
    } else {
        None
    };

    if loops.is_empty() {
        return PreviewRange {
            start,
            end: None,
            note: join(start_note, Some("no loop — to end")),
        };
    }

    if exit_loops.is_empty() {
        let why = if has_entrance {
            "entrance loop ignored — to end"
        } else {
            // Almost certainly a stale loop; playing on is safer than skipping.
            "loop ends before load — to end"
        };
        return PreviewRange {
            start,
            end: None,
            note: join(start_note, Some(why)),
        };
    }

    let end = exit_loops
        .iter()
        .map(|l| l.1)
        .fold(f64::NEG_INFINITY, f64::max);

    // Past the end is the same as "to the end", and the element's own ended
    // event is the reliable signal for that.
    if duration_seconds > 0.0 && end >= duration_seconds {
        return PreviewRange {
            start,
            end: None,
            note: join(start_note, entrance_note),
        };
    }

    PreviewRange {
        start,
        end: Some(end),
        note: join(start_note, entrance_note),
    }
}

fn join(a: Option<&str>, b: Option<&str>) -> Option<String> {
    match (a, b) {
        (None, b) => b.map(str::to_owned),
        (a, None) => a.map(str::to_owned),
        (Some(a), Some(b)) => Some(format!("{a}, {b}")),
    }
}

#[cfg(test)]
mod tests {
    //! tests/unit/GigPreviewTests.cs, plus the marker rules.
    use super::*;

    const DURATION: f64 = 420.0;

    fn cue(kind: CuePointType, seconds: f64, length: Option<f64>, hotcue: i32) -> CuePoint {
        CuePoint {
            start: seconds * 1000.0,
            kind,
            name: None,
            hotcue,
            length,
            order: None,
            repeats: None,
        }
    }
    fn load(seconds: f64) -> CuePoint {
        cue(CuePointType::Load, seconds, None, -1)
    }
    fn looped(seconds: f64, length_seconds: f64) -> CuePoint {
        cue(
            CuePointType::Loop,
            seconds,
            Some(length_seconds * 1000.0),
            -1,
        )
    }
    fn hot(seconds: f64) -> CuePoint {
        cue(CuePointType::Cue, seconds, None, 0)
    }
    fn track_with(cues: Vec<CuePoint>) -> Track {
        Track {
            cue_points: cues,
            ..Track::default()
        }
    }
    fn range(cues: Vec<CuePoint>, duration: f64) -> PreviewRange {
        preview_range(Some(&track_with(cues)), duration)
    }
    fn close(a: Option<f64>, b: f64) -> bool {
        a.is_some_and(|a| (a - b).abs() < 1e-9)
    }

    #[test]
    fn entrance_loop_then_exit_loop_ends_at_the_exit_loop() {
        let r = range(
            vec![load(100.0), looped(105.0, 8.0), looped(280.0, 16.0)],
            DURATION,
        );
        assert!(close(Some(r.start), 100.0));
        assert!(close(r.end, 296.0));
        assert_eq!(r.note.as_deref(), Some("entrance loop ignored"));
    }

    #[test]
    fn only_an_entrance_loop_plays_to_the_end() {
        let r = range(vec![load(100.0), looped(105.0, 8.0)], DURATION);
        assert!(close(Some(r.start), 100.0));
        assert_eq!(r.end, None);
        assert_eq!(r.note.as_deref(), Some("entrance loop ignored — to end"));
    }

    // The boundary is exclusive for entrance loops: "within 30 s" means strictly
    // less than 30 s after the start, so a loop exactly 30 s after is an exit loop.
    #[test]
    fn loop_exactly_30s_after_the_start_is_an_exit_loop() {
        let r = range(vec![load(100.0), looped(130.0, 4.0)], DURATION);
        assert!(close(r.end, 134.0));
        assert_eq!(r.note, None);
    }

    #[test]
    fn loop_just_under_30s_after_the_start_is_an_entrance_loop() {
        let r = range(vec![load(100.0), looped(129.9, 4.0)], DURATION);
        assert_eq!(r.end, None);
        assert_eq!(r.note.as_deref(), Some("entrance loop ignored — to end"));
    }

    #[test]
    fn loop_overlapping_the_load_cue_is_an_entrance_loop() {
        let r = range(vec![load(100.0), looped(96.0, 8.0)], DURATION);
        assert_eq!(r.end, None);
        assert_eq!(r.note.as_deref(), Some("entrance loop ignored — to end"));
    }

    #[test]
    fn no_load_cue_loop_at_10s_is_an_entrance_loop() {
        let r = range(vec![looped(10.0, 8.0)], DURATION);
        assert!(close(Some(r.start), 0.0));
        assert_eq!(r.end, None);
        assert_eq!(
            r.note.as_deref(),
            Some("no load cue, entrance loop ignored — to end")
        );
    }

    // Toni's example: hotcue 1 at the start, the load cue about halfway, a 16-beat
    // loop right after it, hotcue 4 later. Preview used to stop a few seconds in.
    #[test]
    fn gas_chamber_shape_plays_from_the_load_cue_to_the_end() {
        let r = range(
            vec![hot(0.5), load(120.0), looped(121.7, 6.857), hot(180.0)],
            240.0,
        );
        assert!(close(Some(r.start), 120.0));
        assert_eq!(r.end, None);
        assert_eq!(r.note.as_deref(), Some("entrance loop ignored — to end"));
    }

    #[test]
    fn exit_loop_that_ends_latest_wins_among_several() {
        let r = range(
            vec![load(0.0), looped(200.0, 30.0), looped(150.0, 8.0)],
            DURATION,
        );
        assert!(close(r.end, 230.0));
    }

    #[test]
    fn no_loop_plays_to_the_end() {
        let r = range(vec![load(40.0)], DURATION);
        assert!(close(Some(r.start), 40.0));
        assert_eq!(r.end, None);
        assert_eq!(r.note.as_deref(), Some("no loop — to end"));
    }

    #[test]
    fn only_a_loop_ending_before_the_load_cue_is_ignored() {
        let r = range(vec![load(100.0), looped(20.0, 8.0)], DURATION);
        assert_eq!(r.end, None);
        assert_eq!(r.note.as_deref(), Some("loop ends before load — to end"));
    }

    #[test]
    fn exit_loop_past_the_duration_plays_to_the_end() {
        let r = range(vec![load(0.0), looped(400.0, 30.0)], DURATION);
        assert_eq!(r.end, None);
        assert_eq!(r.note, None);
    }

    #[test]
    fn describe_shows_the_entrance_loop_reason() {
        let r = range(vec![load(120.0), looped(121.7, 6.857)], 240.0);
        assert_eq!(r.describe(), "2:00 → end · entrance loop ignored — to end");
    }

    #[test]
    fn no_track_starts_at_zero_with_no_loop() {
        let r = preview_range(None, 100.0);
        assert_eq!(
            (r.start, r.end, r.note.as_deref()),
            (0.0, None, Some("no load cue, no loop — to end"))
        );
    }

    #[test]
    fn markers_skip_the_grid_and_label_hotcues_names_and_loops() {
        let mut named = cue(CuePointType::Cue, 0.1, None, 0);
        named.name = Some("Intro".into());
        let mut placeholder = cue(CuePointType::Load, 0.3, None, 1);
        placeholder.name = Some("N.N.".into());
        let mut grid = cue(CuePointType::AutoGrid, 0.01, None, -1);
        grid.name = Some("AutoGrid".into());
        let track = Track {
            bpm: Some(120.0),
            cue_points: vec![
                grid,
                named,
                placeholder,
                cue(CuePointType::Loop, 0.5, Some(400.0), 2),
            ],
            ..Track::default()
        };
        let markers = markers_for(Some(&track));
        let labels: Vec<_> = markers
            .iter()
            .map(|m| (m.kind.as_str(), m.label.as_deref()))
            .collect();
        assert_eq!(
            labels,
            [
                ("cue", Some("1 · Intro")),
                ("load", Some("2")),
                ("loop", Some("3 · 0.8 beats"))
            ]
        );
        assert!(close(markers[2].end, 0.9));
        assert!(markers_for(None).is_empty());
    }

    #[test]
    fn loop_length_reads_in_beats_when_the_tempo_is_known() {
        assert_eq!(loop_length(500.0, Some(120.0)), "1 beat");
        assert_eq!(loop_length(6857.14, Some(140.0)), "16 beats");
        assert_eq!(loop_length(400.0, Some(120.0)), "0.8 beats");
        assert_eq!(loop_length(400.0, None), "0.4 s");
        assert_eq!(loop_length(2000.0, Some(0.0)), "2 s");
    }

    #[test]
    fn interop_json_is_camel_case_with_nulls() {
        let json = serde_json::to_string(&PreviewRange {
            start: 1.5,
            end: None,
            note: None,
        })
        .unwrap();
        assert_eq!(json, r#"{"start":1.5,"end":null,"note":null}"#);
    }
}
