//! One deck: a track's decoded frames on their way to the mixer, through tempo, sample-rate conversion and the EQ.
//!
//! ```text
//! pushed frames ─► queue ─► WSOLA (tempo, key lock on) ─► resampler (track rate → output rate; tempo when key lock
//!                                                          is off) ─► EQ ─► mixer
//! ```
//!
//! The deck counts its position in track frames from the output it has produced, so the position is exact whatever the
//! stretcher and resampler buffer internally.

use crate::CHANNELS;
use crate::eq::{Eq, EqGains};
use crate::resample::Resampler;
use crate::stretch::Wsola;

/// Frames moved between the stages per step.
const CHUNK: usize = 512;

/// What a call to [`Deck::render`] produced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rendered {
    /// Frames written; the rest of the buffer is silence.
    pub frames: usize,
    /// The track reached its end within this call.
    pub ended: bool,
    /// The host has not pushed frames fast enough: the rest of the buffer is silence and the deck waits.
    pub starved: bool,
}

#[derive(Debug)]
pub struct Deck {
    out_rate: u32,
    track_rate: u32,
    /// The track frames still allowed into the chain before the end point; `None` = until the input ends.
    remaining: Option<u64>,
    /// The track frame the next pushed frame is (the start point plus the frames taken in so far).
    fed: u64,
    queue: Vec<f32>,
    queue_read: usize,
    input_ended: bool,
    stretch: Wsola,
    resample: Resampler,
    eq: Eq,
    tempo: f64,
    key_lock: bool,
    /// Track frames from the file's start.
    position: f64,
    scratch: Vec<f32>,
    ended: bool,
}

impl Deck {
    /// A deck that plays a track at `track_rate` from `start` seconds to `end` (or to the end of its input).
    #[must_use]
    pub fn new(out_rate: u32, track_rate: u32, start: f64, end: Option<f64>) -> Self {
        let start_frames = (start.max(0.0) * f64::from(track_rate)).round();
        let mut deck = Self {
            out_rate,
            track_rate,
            remaining: None,
            fed: start_frames as u64,
            queue: Vec::new(),
            queue_read: 0,
            input_ended: false,
            stretch: Wsola::new(),
            resample: Resampler::new(),
            eq: Eq::new(out_rate),
            tempo: 1.0,
            key_lock: true,
            position: start_frames,
            scratch: vec![0.0; CHUNK * CHANNELS],
            ended: false,
        };
        deck.set_end(end);
        deck
    }

    /// Moves the end point. Only a point not yet reached takes effect.
    pub fn set_end(&mut self, end: Option<f64>) {
        let fed = self.fed_frames();
        self.remaining = end.map(|e| {
            let end_frames = (e * f64::from(self.track_rate)).round().max(0.0) as u64;
            end_frames.saturating_sub(fed)
        });
    }

    fn fed_frames(&self) -> u64 {
        self.fed
    }

    /// Hands decoded frames (stereo, at the track's rate, continuing from the last ones) to the deck.
    pub fn push(&mut self, frames: &[f32]) {
        if self.queue_read > 0 && self.queue_read * CHANNELS * 2 >= self.queue.len() {
            self.queue.drain(..self.queue_read * CHANNELS);
            self.queue_read = 0;
        }
        self.queue.extend_from_slice(frames);
    }

    /// No more frames will come: the deck plays out what it has.
    pub fn end_input(&mut self) {
        self.input_ended = true;
    }

    /// Frames pushed but not yet taken in, at the track's rate.
    #[must_use]
    pub fn queued_frames(&self) -> usize {
        self.queue.len() / CHANNELS - self.queue_read
    }

    #[must_use]
    pub fn input_ended(&self) -> bool {
        self.input_ended || self.remaining == Some(0)
    }

    #[must_use]
    pub fn track_rate(&self) -> u32 {
        self.track_rate
    }

    /// The playing position in track seconds.
    #[must_use]
    pub fn position(&self) -> f64 {
        self.position / f64::from(self.track_rate)
    }

    #[must_use]
    pub fn tempo(&self) -> f64 {
        self.tempo
    }

    /// Tempo relative to the track's own: 1.05 plays 5% faster. With key lock on the pitch stays; off, it moves with
    /// the tempo like a turntable.
    pub fn set_tempo(&mut self, tempo: f64) {
        self.tempo = tempo.clamp(0.5, 2.0);
    }

    pub fn set_key_lock(&mut self, on: bool) {
        self.key_lock = on;
    }

    pub fn set_eq(&mut self, gains: EqGains) {
        self.eq.set(gains);
    }

    #[must_use]
    pub fn eq(&self) -> EqGains {
        self.eq.gains()
    }

    #[must_use]
    pub fn is_ended(&self) -> bool {
        self.ended
    }

    /// Track seconds the deck moves per output frame at its current tempo.
    #[must_use]
    pub fn seconds_per_output_frame(&self) -> f64 {
        self.tempo / f64::from(self.out_rate)
    }

    /// Fills `out` (stereo, at the output rate) with as much as the deck has. What it cannot fill is silence.
    pub fn render(&mut self, out: &mut [f32]) -> Rendered {
        let want = out.len() / CHANNELS;
        let mut result = Rendered::default();
        if self.ended {
            out.fill(0.0);
            result.ended = true;
            return result;
        }
        let rate_step = f64::from(self.track_rate) / f64::from(self.out_rate);
        let (stretch_tempo, resample_step) = if self.key_lock {
            (self.tempo, rate_step)
        } else {
            (1.0, rate_step * self.tempo)
        };
        let mut filled = 0;
        while filled < want {
            let n = self
                .resample
                .pull(&mut out[filled * CHANNELS..], resample_step);
            filled += n;
            if filled == want {
                break;
            }
            if n > 0 {
                continue;
            }
            if self.resample.is_done() {
                self.ended = true;
                result.ended = true;
                break;
            }
            // The resampler needs more: from the stretcher.
            let m = self.stretch.pull(&mut self.scratch, stretch_tempo);
            if m > 0 {
                self.resample.push(&self.scratch[..m * CHANNELS]);
                continue;
            }
            if self.stretch.is_done() {
                self.resample.finish();
                continue;
            }
            // The stretcher needs more: from the queue, up to the end point.
            let mut take = self.queued_frames().min(CHUNK * 4);
            if let Some(r) = self.remaining {
                take = take.min(usize::try_from(r).unwrap_or(usize::MAX));
            }
            if take > 0 {
                let from = self.queue_read * CHANNELS;
                self.stretch.push(&self.queue[from..from + take * CHANNELS]);
                self.queue_read += take;
                self.fed += take as u64;
                if let Some(r) = self.remaining.as_mut() {
                    *r -= take as u64;
                }
                continue;
            }
            if self.input_ended() {
                self.stretch.finish();
                continue;
            }
            result.starved = true;
            break;
        }
        out[filled * CHANNELS..].fill(0.0);
        self.eq.process(&mut out[..filled * CHANNELS]);
        self.position += filled as f64 * rate_step * self.tempo;
        result.frames = filled;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp(frames: usize, from: usize) -> Vec<f32> {
        (from..from + frames)
            .flat_map(|i| [i as f32 / 1e6, -(i as f32) / 1e6])
            .collect()
    }

    fn play_all(deck: &mut Deck, block: usize) -> Vec<f32> {
        let mut out = Vec::new();
        let mut buf = vec![0.0; block * CHANNELS];
        for _ in 0..100_000 {
            let r = deck.render(&mut buf);
            out.extend_from_slice(&buf[..r.frames * CHANNELS]);
            if r.ended || r.starved {
                break;
            }
        }
        out
    }

    #[test]
    fn plays_exactly_from_start_to_end_at_the_same_rate() {
        // The host decodes from the start point, so the first pushed frame is the start.
        let mut deck = Deck::new(48_000, 48_000, 1.0, Some(2.0));
        deck.push(&ramp(100_000, 48_000));
        deck.end_input();
        let out = play_all(&mut deck, 128);
        assert_eq!(out.len() / CHANNELS, 48_000);
        let expected = ramp(48_000, 48_000);
        let worst = out
            .iter()
            .zip(&expected)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(worst < 1e-6, "worst {worst}");
        assert!((deck.position() - 2.0).abs() < 1e-9);
        assert!(deck.is_ended());
    }

    #[test]
    fn resamples_to_the_output_rate() {
        let mut deck = Deck::new(48_000, 44_100, 0.0, None);
        deck.push(&ramp(44_100, 0));
        deck.end_input();
        let out = play_all(&mut deck, 500);
        assert_eq!(out.len() / CHANNELS, 48_000);
        assert!((deck.position() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn tempo_shortens_the_track_with_or_without_key_lock() {
        for key_lock in [true, false] {
            let mut deck = Deck::new(44_100, 44_100, 0.0, None);
            deck.set_tempo(1.05);
            deck.set_key_lock(key_lock);
            deck.push(&ramp(44_100 * 2, 0));
            deck.end_input();
            let out = play_all(&mut deck, 256);
            let expected = (88_200.0 / 1.05f64).ceil() as usize;
            let got = out.len() / CHANNELS;
            assert!(
                got.abs_diff(expected) <= 1,
                "key lock {key_lock}: {got} vs {expected}"
            );
        }
    }

    #[test]
    fn starves_and_recovers() {
        let mut deck = Deck::new(48_000, 48_000, 0.0, None);
        deck.push(&ramp(10_000, 0));
        let mut buf = vec![1.0; 128 * CHANNELS];
        let mut total = 0;
        loop {
            let r = deck.render(&mut buf);
            total += r.frames;
            if r.starved {
                assert!(buf[r.frames * CHANNELS..].iter().all(|x| *x == 0.0));
                break;
            }
        }
        // WSOLA holds back what it needs to look ahead; the rest came out.
        assert!(total > 5_000, "{total}");
        deck.push(&ramp(10_000, 10_000));
        deck.end_input();
        total += play_all(&mut deck, 128).len() / CHANNELS;
        assert_eq!(total, 20_000);
    }
}
