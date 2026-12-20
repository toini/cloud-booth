//! Streaming sample-rate conversion by 4-point cubic Hermite interpolation. It converts a track's rate to the output
//! rate, and doubles as varispeed (tempo without key lock, like a turntable) by scaling the step.
//!
//! At a step of exactly 1 it is transparent: every output frame is an input frame, bit for bit.

use crate::CHANNELS;

/// Positions this close below the end count as at it, so float drift in the step adds no extra frame.
const END_SLACK: f64 = 1e-6;

#[derive(Debug, Default)]
pub struct Resampler {
    /// Stereo frames; `buf[0]` is the frame before `pos`'s integer part can reach (history for the interpolator).
    buf: Vec<f32>,
    /// Read position in frames into `buf`.
    pos: f64,
    /// When the input has ended: the number of real frames in `buf` (after the padding added by [`Self::finish`]).
    end: Option<f64>,
}

impl Resampler {
    #[must_use]
    pub fn new() -> Self {
        // One silent frame of history, so the first real frame sits at index 1.
        Self {
            buf: vec![0.0; CHANNELS],
            pos: 1.0,
            end: None,
        }
    }

    /// Forgets everything, as after a seek.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn push(&mut self, frames: &[f32]) {
        debug_assert!(self.end.is_none(), "push after finish");
        self.buf.extend_from_slice(frames);
    }

    /// No more input: what is buffered plays out to its last frame.
    pub fn finish(&mut self) {
        if self.end.is_none() {
            self.end = Some((self.buf.len() / CHANNELS) as f64);
            // Two frames of silence for the interpolator's look-ahead.
            self.buf.extend_from_slice(&[0.0; 2 * CHANNELS]);
        }
    }

    /// True once the input has ended and every frame of it has been read.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.end.is_some_and(|end| self.pos >= end - END_SLACK)
    }

    /// Writes up to `out.len() / 2` frames, stepping `step` input frames per output frame. Returns the frames written:
    /// fewer than asked when it needs more input (or the input has ended).
    pub fn pull(&mut self, out: &mut [f32], step: f64) -> usize {
        let frames_in = self.buf.len() / CHANNELS;
        let mut written = 0;
        for frame in out.as_chunks_mut::<CHANNELS>().0 {
            if let Some(end) = self.end
                && self.pos >= end - END_SLACK
            {
                break;
            }
            let i = self.pos.floor() as usize;
            if i + 2 >= frames_in {
                break;
            }
            let x = (self.pos - i as f64) as f32;
            for (c, sample) in frame.iter_mut().enumerate() {
                let at = |k: usize| self.buf[k * CHANNELS + c];
                *sample = if x == 0.0 {
                    at(i)
                } else {
                    hermite(at(i - 1), at(i), at(i + 1), at(i + 2), x)
                };
            }
            self.pos += step;
            written += 1;
        }
        self.compact();
        written
    }

    /// Drops frames the interpolator can no longer reach.
    fn compact(&mut self) {
        let keep_from = (self.pos.floor() as usize).saturating_sub(1);
        if keep_from >= 4096 {
            self.buf.drain(..keep_from * CHANNELS);
            self.pos -= keep_from as f64;
            if let Some(end) = self.end.as_mut() {
                *end -= keep_from as f64;
            }
        }
    }
}

fn hermite(ym1: f32, y0: f32, y1: f32, y2: f32, x: f32) -> f32 {
    let c1 = 0.5 * (y1 - ym1);
    let c2 = ym1 - 2.5 * y0 + 2.0 * y1 - 0.5 * y2;
    let c3 = 0.5 * (y2 - ym1) + 1.5 * (y0 - y1);
    ((c3 * x + c2) * x + c1) * x + y0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp(frames: usize) -> Vec<f32> {
        (0..frames).flat_map(|i| [i as f32, -(i as f32)]).collect()
    }

    fn run(input: &[f32], step: f64, chunk: usize) -> Vec<f32> {
        let mut r = Resampler::new();
        let mut out = Vec::new();
        let mut buf = vec![0.0; 2 * 300];
        for piece in input.chunks(chunk * CHANNELS) {
            r.push(piece);
            loop {
                let n = r.pull(&mut buf, step);
                out.extend_from_slice(&buf[..n * CHANNELS]);
                if n == 0 {
                    break;
                }
            }
        }
        r.finish();
        while !r.is_done() {
            let n = r.pull(&mut buf, step);
            out.extend_from_slice(&buf[..n * CHANNELS]);
        }
        out
    }

    #[test]
    fn a_step_of_one_is_bit_exact_whatever_the_chunking() {
        let input = ramp(10_000);
        for chunk in [1, 7, 128, 4096, 10_000] {
            assert_eq!(run(&input, 1.0, chunk), input, "chunk {chunk}");
        }
    }

    #[test]
    fn output_length_follows_the_step() {
        let input = ramp(44_100);
        let out = run(&input, 44_100.0 / 48_000.0, 512);
        assert_eq!(out.len() / CHANNELS, 48_000);
        let half = run(&input, 2.0, 512);
        assert_eq!(half.len() / CHANNELS, 22_050);
    }

    #[test]
    fn interpolates_a_line_exactly() {
        // Cubic Hermite reproduces a straight line between its points.
        let input = ramp(1_000);
        let out = run(&input, 0.5, 64);
        for (j, frame) in out
            .as_chunks::<CHANNELS>()
            .0
            .iter()
            .enumerate()
            .take(1_990)
            .skip(2)
        {
            let expected = j as f32 * 0.5;
            assert!(
                (frame[0] - expected).abs() < 1e-3,
                "frame {j}: {} vs {expected}",
                frame[0]
            );
            assert!((frame[1] + expected).abs() < 1e-3);
        }
    }
}
