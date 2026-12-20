//! Planning the move from one track to the next: gapless, a plain crossfade, or a beat-matched crossfade.
//!
//! A beat-matched transition plays the incoming track at the outgoing one's tempo, starts it on the same beat of the
//! bar, cross-fades over a number of beats ending on the outgoing track's last beat before its end, and afterwards
//! glides the new track back to its own tempo. In gig preview the ends come from the cue points (ADR 20261018-47:
//! from the load cue to the end of the last loop), so the fade lands where the DJ planned to mix.

use crate::beatgrid::Beatgrid;

/// A host-chosen id for a loaded track.
pub type TrackId = u64;

/// Beats in a bar. Traktor's grid anchor sits on a downbeat.
const BEATS_PER_BAR: f64 = 4.0;

/// One track as the engine plays it.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackPlan {
    pub id: TrackId,
    /// The decoded audio's sample rate.
    pub sample_rate: u32,
    /// Where playback starts, in track seconds.
    pub start: f64,
    /// Where it stops, in track seconds. In gig preview that is the end of the last loop; otherwise the host passes the
    /// decoder's [`duration`](crate::decode::Decoder::duration). `None` plays to the end of the file, but then no
    /// fade can be planned into the next track, which follows gaplessly.
    pub end: Option<f64>,
    pub grid: Option<Beatgrid>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransitionOptions {
    /// Length of a crossfade between two tracks with beatgrids, in the outgoing track's beats. 0 = gapless.
    pub crossfade_beats: u32,
    /// Length of a crossfade when either track has no beatgrid, in seconds. 0 = gapless.
    pub crossfade_seconds: f64,
    /// Beat-match only when the incoming track needs at most this tempo change (0.08 = ±8%, a turntable's range).
    pub max_tempo_change: f64,
    /// After a beat-matched fade, the new track glides back to its own tempo over this many of its beats. 0 keeps the
    /// matched tempo.
    pub glide_beats: u32,
    pub beat_match: bool,
}

impl Default for TransitionOptions {
    fn default() -> Self {
        Self {
            crossfade_beats: 16,
            crossfade_seconds: 0.0,
            max_tempo_change: 0.08,
            glide_beats: 32,
            beat_match: true,
        }
    }
}

impl TransitionOptions {
    /// Back to back with no gap and no overlap: what the player does today.
    pub const GAPLESS: Self = Self {
        crossfade_beats: 0,
        crossfade_seconds: 0.0,
        max_tempo_change: 0.0,
        glide_beats: 0,
        beat_match: false,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransitionKind {
    Gapless,
    Crossfade,
    BeatMatched,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transition {
    pub kind: TransitionKind,
    /// When the outgoing track reaches this (track seconds), the incoming one starts and the fade begins.
    pub fade_start: f64,
    /// Where the outgoing track stops (track seconds); the fade ends here. `None`: at the end of its file.
    pub out_end: Option<f64>,
    /// Where the incoming track starts, in its own seconds. The host decodes from here.
    pub in_start: f64,
    /// The incoming track's tempo during the fade, relative to its own (1.03 = 3% faster), planned for the outgoing
    /// track playing at `out_tempo`. The engine rescales it if the outgoing tempo differs when the fade starts.
    pub in_tempo: f64,
    pub out_tempo: f64,
    /// Beats the incoming track takes to glide back to its own tempo after the fade.
    pub glide_beats: u32,
}

impl Transition {
    fn gapless(out: &TrackPlan, inc: &TrackPlan) -> Self {
        Self {
            kind: TransitionKind::Gapless,
            fade_start: out.end.unwrap_or(f64::INFINITY),
            out_end: out.end,
            in_start: inc.start,
            in_tempo: 1.0,
            out_tempo: 1.0,
            glide_beats: 0,
        }
    }
}

/// Plans the transition from `out`, playing at `out_tempo`, into `inc`.
#[must_use]
pub fn plan(
    out: &TrackPlan,
    out_tempo: f64,
    inc: &TrackPlan,
    opts: &TransitionOptions,
) -> Transition {
    let Some(out_end) = out.end else {
        return Transition::gapless(out, inc);
    };
    if let (Some(og), Some(ig)) = (out.grid, inc.grid)
        && opts.crossfade_beats > 0
    {
        let ratio = tempo_ratio(og.bpm() * out_tempo, ig.bpm());
        let matched = opts.beat_match && (ratio - 1.0).abs() <= opts.max_tempo_change + 1e-9;
        let in_tempo = if matched { ratio } else { 1.0 };
        if let Some(t) = beat_fade(
            out,
            og,
            out_end,
            out_tempo,
            inc,
            ig,
            in_tempo,
            opts.crossfade_beats,
        ) {
            return Transition {
                kind: if matched {
                    TransitionKind::BeatMatched
                } else {
                    TransitionKind::Crossfade
                },
                out_tempo,
                glide_beats: if matched { opts.glide_beats } else { 0 },
                ..t
            };
        }
        return Transition::gapless(out, inc);
    }
    if opts.crossfade_seconds > 0.0 {
        // In the outgoing track's seconds, at the tempo it plays at; never longer than either track's playable part.
        let mut fade = opts.crossfade_seconds * out_tempo;
        fade = fade.min(out_end - out.start);
        if let Some(in_end) = inc.end {
            fade = fade.min((in_end - inc.start) * out_tempo);
        }
        if fade > 0.0 {
            return Transition {
                kind: TransitionKind::Crossfade,
                fade_start: out_end - fade,
                out_end: Some(out_end),
                in_start: inc.start,
                in_tempo: 1.0,
                out_tempo,
                glide_beats: 0,
            };
        }
    }
    Transition::gapless(out, inc)
}

/// The tempo the incoming track must play at, relative to its own, to match `out_bpm`. Half and double time count:
/// a 70 BPM track under a 140 BPM one matches at 1.0, not 2.0.
fn tempo_ratio(out_bpm: f64, in_bpm: f64) -> f64 {
    [1.0, 2.0, 0.5]
        .into_iter()
        .map(|m| out_bpm * m / in_bpm)
        .min_by(|a, b| (a - 1.0).abs().total_cmp(&(b - 1.0).abs()))
        .unwrap_or(1.0)
}

/// A fade of `beats` outgoing beats (halved until both tracks have room), ending on the outgoing track's last beat
/// before its end, with the incoming track entering on the same beat of the bar.
#[allow(clippy::too_many_arguments)]
fn beat_fade(
    out: &TrackPlan,
    og: Beatgrid,
    out_end: f64,
    out_tempo: f64,
    inc: &TrackPlan,
    ig: Beatgrid,
    in_tempo: f64,
    beats: u32,
) -> Option<Transition> {
    let end = og.beat_at_or_before(out_end);
    let mut beats = f64::from(beats);
    while beats >= 1.0 {
        let fade_start = end - beats * og.beat_length();
        // The bar position of the fade's first beat, which the incoming track's first beat takes.
        let bar_beat = og.beat_at(fade_start).round().rem_euclid(BEATS_PER_BAR);
        let mut in_beat = ig.beat_at(ig.beat_at_or_after(inc.start)).round();
        while (in_beat.rem_euclid(BEATS_PER_BAR) - bar_beat).abs() > 0.5 {
            in_beat += 1.0;
        }
        let in_start = ig.time_of(in_beat);
        // The fade, in the incoming track's own seconds.
        let fade_in_track = beats * og.beat_length() / out_tempo * in_tempo;
        let in_room = inc.end.is_none_or(|e| in_start + fade_in_track <= e);
        if fade_start >= out.start && in_room {
            return Some(Transition {
                kind: TransitionKind::BeatMatched,
                fade_start,
                out_end: Some(end),
                in_start,
                in_tempo,
                out_tempo,
                glide_beats: 0,
            });
        }
        beats /= 2.0;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: TrackId, start: f64, end: Option<f64>, bpm: Option<f64>) -> TrackPlan {
        TrackPlan {
            id,
            sample_rate: 44_100,
            start,
            end,
            grid: bpm.and_then(|b| Beatgrid::new(b, 0.0)),
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn gapless_when_asked_or_when_nothing_is_known() {
        let a = track(1, 0.0, Some(100.0), Some(128.0));
        let b = track(2, 3.0, Some(200.0), Some(126.0));
        let t = plan(&a, 1.0, &b, &TransitionOptions::GAPLESS);
        assert_eq!(t.kind, TransitionKind::Gapless);
        assert_eq!(t.out_end, Some(100.0));
        assert!(close(t.in_start, 3.0));

        let open_ended = track(1, 0.0, None, Some(128.0));
        assert_eq!(
            plan(&open_ended, 1.0, &b, &TransitionOptions::default()).kind,
            TransitionKind::Gapless
        );

        let no_grid = track(1, 0.0, Some(100.0), None);
        assert_eq!(
            plan(&no_grid, 1.0, &b, &TransitionOptions::default()).kind,
            TransitionKind::Gapless
        );
    }

    #[test]
    fn beat_matches_within_range() {
        // 128 out, 125 in: the incoming plays 2.4% faster.
        let a = track(1, 0.0, Some(120.0), Some(128.0));
        let b = track(2, 0.0, Some(300.0), Some(125.0));
        let t = plan(&a, 1.0, &b, &TransitionOptions::default());
        assert_eq!(t.kind, TransitionKind::BeatMatched);
        assert!(close(t.in_tempo, 128.0 / 125.0));
        let beat = 60.0 / 128.0;
        // 120 s is beat 256 exactly: the fade is the 16 beats before it.
        assert!(close(t.out_end.unwrap(), 256.0 * beat));
        assert!(close(t.fade_start, 240.0 * beat));
        assert_eq!(t.glide_beats, 32);
    }

    #[test]
    fn the_fade_ends_on_the_last_beat_before_the_end() {
        let a = track(1, 0.0, Some(100.3), Some(120.0));
        let b = track(2, 0.0, None, Some(120.0));
        let t = plan(&a, 1.0, &b, &TransitionOptions::default());
        assert!(close(t.out_end.unwrap(), 100.0));
        assert!(close(t.fade_start, 92.0));
    }

    #[test]
    fn the_incoming_track_enters_on_the_same_beat_of_the_bar() {
        // Outgoing fade starts on beat 184 (bar position 0). The incoming load cue is on beat 9 (position 1), so it
        // enters at beat 12, the next downbeat.
        let a = track(1, 0.0, Some(100.0), Some(120.0));
        let b = track(2, 4.5, None, Some(120.0));
        let t = plan(&a, 1.0, &b, &TransitionOptions::default());
        assert!(close(t.fade_start, 92.0));
        assert!(close(t.in_start, 6.0));

        // A load cue between beats moves to the next beat first.
        let c = track(3, 5.8, None, Some(120.0));
        assert!(close(
            plan(&a, 1.0, &c, &TransitionOptions::default()).in_start,
            6.0
        ));
    }

    #[test]
    fn half_and_double_time_match() {
        let a = track(1, 0.0, Some(100.0), Some(140.0));
        let b = track(2, 0.0, None, Some(71.0));
        let t = plan(&a, 1.0, &b, &TransitionOptions::default());
        assert_eq!(t.kind, TransitionKind::BeatMatched);
        assert!(close(t.in_tempo, 70.0 / 71.0));
    }

    #[test]
    fn too_far_apart_is_a_plain_crossfade_on_the_beat() {
        let a = track(1, 0.0, Some(100.0), Some(128.0));
        let b = track(2, 0.0, None, Some(100.0));
        let t = plan(&a, 1.0, &b, &TransitionOptions::default());
        assert_eq!(t.kind, TransitionKind::Crossfade);
        assert!(close(t.in_tempo, 1.0));
        assert_eq!(t.glide_beats, 0);
    }

    #[test]
    fn the_outgoing_tempo_counts() {
        // The outgoing track already plays 2% fast: the incoming must match that.
        let a = track(1, 0.0, Some(100.0), Some(125.0));
        let b = track(2, 0.0, None, Some(125.0));
        let t = plan(&a, 1.02, &b, &TransitionOptions::default());
        assert!(close(t.in_tempo, 1.02));
        assert!(close(t.out_tempo, 1.02));
    }

    #[test]
    fn a_short_track_gets_a_shorter_fade() {
        // 4 s of track at 120 BPM is 8 beats: 16 does not fit, 8 does... from the snapped end at 4.0 back to 0.0.
        let a = track(1, 0.0, Some(4.2), Some(120.0));
        let b = track(2, 0.0, None, Some(120.0));
        let t = plan(&a, 1.0, &b, &TransitionOptions::default());
        assert!(close(t.fade_start, 0.0));
        assert!(close(t.out_end.unwrap(), 4.0));

        // And an incoming track too short for the fade halves it as well.
        let long = track(1, 0.0, Some(100.0), Some(120.0));
        let short = track(2, 0.0, Some(3.0), Some(120.0));
        let t = plan(&long, 1.0, &short, &TransitionOptions::default());
        assert!(close(100.0 - t.fade_start, 2.0));
    }

    #[test]
    fn timed_crossfade_without_grids() {
        let opts = TransitionOptions {
            crossfade_seconds: 6.0,
            ..TransitionOptions::default()
        };
        let a = track(1, 0.0, Some(100.0), None);
        let b = track(2, 10.0, Some(200.0), Some(120.0));
        let t = plan(&a, 1.0, &b, &opts);
        assert_eq!(t.kind, TransitionKind::Crossfade);
        assert!(close(t.fade_start, 94.0));
        assert!(close(t.in_start, 10.0));
    }
}
