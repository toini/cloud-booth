//! Streaming sample-rate conversion by windowed-sinc interpolation. It converts a track's rate to the output rate, and
//! doubles as varispeed (tempo without key lock, like a turntable) by scaling the step.
//!
//! At a step of exactly 1 it is transparent: every output frame is an input frame, bit for bit. Above 1 the kernel is
//! stretched by the step, so what the output rate cannot hold is filtered out instead of folding back as false tones.

//!
//! The kernel reaches past a track's first and last frame. It finds the track mirrored there, not silence, so a sound
//! that goes on from one track to the next has no dip where they meet.

use std::sync::OnceLock;

use crate::CHANNELS;

/// Zero crossings of the sinc on each side of the centre.
const LOBES: usize = 24;
/// Kernel points per zero crossing; between them it is interpolated linearly.
const POINTS: usize = 512;
/// Kaiser window shape: about 80 dB of stop band.
const BETA: f64 = 8.0;
/// Input frames kept behind the read position: enough for a 96 kHz track on a 44.1 kHz output at double tempo.
const HISTORY: usize = LOBES * 5;

/// Positions this close below the end count as at it, so float drift in the step adds no extra frame.
const END_SLACK: f64 = 1e-6;

/// One side of the kernel: `POINTS + 1` rows, one per distance to the nearest frame, each holding the weights of the
/// `LOBES` frames from there on. A row is read straight through, which keeps a TV's small cache out of it.
type Kernel = Vec<[f32; LOBES]>;

static KERNEL: OnceLock<Kernel> = OnceLock::new();

/// The kernel. Computed on the first call, so make that one before the audio thread needs it.
pub fn kernel() -> &'static Kernel {
    KERNEL.get_or_init(|| {
        let bessel = |x: f64| {
            let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
            while term > sum * 1e-12 {
                term *= (x / (2.0 * k)).powi(2);
                sum += term;
                k += 1.0;
            }
            sum
        };
        let weight = |d: f64| {
            let edge = d / LOBES as f64;
            if edge >= 1.0 {
                return 0.0;
            }
            let a = std::f64::consts::PI * d;
            let sinc = if d == 0.0 { 1.0 } else { a.sin() / a };
            (sinc * bessel(BETA * (1.0 - edge * edge).sqrt()) / bessel(BETA)) as f32
        };
        (0..=POINTS)
            .map(|p| std::array::from_fn(|n| weight(n as f64 + p as f64 / POINTS as f64)))
            .collect()
    })
}

#[derive(Debug, Default)]
pub struct Resampler {
    /// Stereo frames, starting with up to `HISTORY` frames that `pos` has passed.
    buf: Vec<f32>,
    /// Read position in frames into `buf`.
    pos: f64,
    /// When the input has ended: the number of real frames in `buf` (after the padding added by [`Self::finish`]).
    end: Option<f64>,
    /// The history before the first frame has been filled in.
    started: bool,
}

impl Resampler {
    #[must_use]
    pub fn new() -> Self {
        // Silence before the first real frame.
        Self {
            buf: vec![0.0; HISTORY * CHANNELS],
            pos: HISTORY as f64,
            end: None,
            started: false,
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
            let frames = self.buf.as_chunks::<CHANNELS>().0;
            let real = &frames[if self.started { 0 } else { HISTORY }..];
            let tail: Vec<f32> = (1..=HISTORY + 1)
                .flat_map(|k| mirrored(real.iter().rev(), k))
                .collect();
            self.buf.extend_from_slice(&tail);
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
        let kernel = kernel();
        let frames_in = self.buf.len() / CHANNELS;
        // The kernel's width in input frames follows the step once that passes 1.
        let scale = if step > 1.0 { 1.0 / step } else { 1.0 };
        let reach = ((LOBES as f64 / scale).ceil() as usize).min(HISTORY);
        let mut written = 0;
        if !self.started && self.pos as usize + reach < frames_in {
            self.start();
        }
        for frame in out.as_chunks_mut::<CHANNELS>().0 {
            if let Some(end) = self.end
                && self.pos >= end - END_SLACK
            {
                break;
            }
            let i = self.pos.floor() as usize;
            if i + reach >= frames_in {
                break;
            }
            let x = self.pos - i as f64;
            if x == 0.0 && step <= 1.0 {
                frame.copy_from_slice(&self.buf[i * CHANNELS..(i + 1) * CHANNELS]);
            } else {
                let frames = self.buf.as_chunks::<CHANNELS>().0;
                let behind = frames[i + 1 - reach..=i].iter().rev();
                let ahead = frames[i + 1..=i + reach].iter();
                let a = side(kernel, behind, x, scale);
                let b = side(kernel, ahead, 1.0 - x, scale);
                for (c, sample) in frame.iter_mut().enumerate() {
                    *sample = (a[c] + b[c]) * scale as f32;
                }
            }
            self.pos += step;
            written += 1;
        }
        self.compact();
        written
    }

    /// Fills the history before the first frame.
    fn start(&mut self) {
        self.started = true;
        let (history, real) = self.buf.split_at_mut(HISTORY * CHANNELS);
        let real = real.as_chunks::<CHANNELS>().0;
        for (k, frame) in (1..).zip(history.as_chunks_mut::<CHANNELS>().0.iter_mut().rev()) {
            *frame = mirrored(real.iter(), k);
        }
    }

    /// Drops frames the kernel can no longer reach.
    fn compact(&mut self) {
        let keep_from = (self.pos.floor() as usize).saturating_sub(HISTORY);
        if keep_from >= 4096 {
            self.buf.drain(..keep_from * CHANNELS);
            self.pos -= keep_from as f64;
            if let Some(end) = self.end.as_mut() {
                *end -= keep_from as f64;
            }
        }
    }
}

/// The frame `k` places outside an edge: the track turned about its outermost frame, which carries on both its value
/// and its slope. `inwards` starts at that frame.
fn mirrored<'a>(
    mut inwards: impl Iterator<Item = &'a [f32; CHANNELS]>,
    k: usize,
) -> [f32; CHANNELS] {
    let Some(edge) = inwards.next() else {
        return [0.0; CHANNELS];
    };
    let inner = inwards.nth(k - 1).unwrap_or(edge);
    std::array::from_fn(|c| 2.0 * edge[c] - inner[c])
}

/// The frames on one side of the read position, weighed by the kernel: the nearest is `distance` (0 to 1) input frames
/// away.
fn side<'a>(
    kernel: &Kernel,
    frames: impl Iterator<Item = &'a [f32; CHANNELS]>,
    distance: f64,
    scale: f64,
) -> [f32; CHANNELS] {
    let mut sum = [0.0; CHANNELS];
    let mut add = |frame: &[f32; CHANNELS], weight: f32| {
        for (s, v) in sum.iter_mut().zip(frame) {
            *s += v * weight;
        }
    };
    // The row for a distance, and how far it is towards the next one.
    let row = |d: f64| {
        let at = d * POINTS as f64;
        let p = (at as usize).min(POINTS - 1);
        (p, (at - p as f64) as f32)
    };
    if scale >= 1.0 {
        // Every frame is a whole lobe further out, so one pair of rows has all the weights.
        let (p, x) = row(distance);
        for ((frame, near), far) in frames.zip(&kernel[p]).zip(&kernel[p + 1]) {
            add(frame, near + (far - near) * x);
        }
    } else {
        for (n, frame) in frames.enumerate() {
            let d = (distance + n as f64) * scale;
            let lobe = d as usize;
            if lobe >= LOBES {
                break;
            }
            let (p, x) = row(d - lobe as f64);
            let (near, far) = (kernel[p][lobe], kernel[p + 1][lobe]);
            add(frame, near + (far - near) * x);
        }
    }
    sum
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

    /// Level (dB) and what is left besides the tone (dB below it), for a tone of `hz` through the resampler.
    fn tone(hz: f64, from: f64, to: f64) -> (f64, f64) {
        let w = std::f64::consts::TAU * hz;
        let input: Vec<f32> = (0..from as usize)
            .flat_map(|i| [(0.5 * (w * i as f64 / from).sin()) as f32; 2])
            .collect();
        let out = run(&input, from / to, 512);
        let (skip, n) = (to as usize / 4, to as usize / 2);
        let x = |i: usize| f64::from(out[(skip + i) * CHANNELS]);
        let (mut ss, mut sc, mut cc, mut xs, mut xc) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for i in 0..n {
            let (sin, cos) = (w * i as f64 / to).sin_cos();
            ss += sin * sin;
            sc += sin * cos;
            cc += cos * cos;
            xs += x(i) * sin;
            xc += x(i) * cos;
        }
        let d = ss * cc - sc * sc;
        let (a, b) = ((xs * cc - xc * sc) / d, (xc * ss - xs * sc) / d);
        let (mut rest, mut power) = (0.0, 0.0);
        for i in 0..n {
            let (sin, cos) = (w * i as f64 / to).sin_cos();
            let m = a * sin + b * cos;
            rest += (x(i) - m).powi(2);
            power += m * m;
        }
        (
            20.0 * (a.hypot(b) / 0.5).log10(),
            10.0 * (rest / power).log10(),
        )
    }

    #[test]
    fn tones_keep_their_level_and_gain_no_false_ones() {
        for (from, to) in [
            (44_100.0, 48_000.0),
            (48_000.0, 44_100.0),
            (96_000.0, 48_000.0),
        ] {
            for hz in [100.0, 1_000.0, 5_000.0, 10_000.0, 15_000.0, 18_000.0] {
                let (level, rest) = tone(hz, from, to);
                assert!(level.abs() < 0.1, "{hz} Hz, {from} to {to}: {level:.2} dB");
                assert!(
                    rest < -75.0,
                    "{hz} Hz, {from} to {to}: rest at {rest:.0} dB"
                );
            }
        }
    }

    #[test]
    fn a_slower_output_drops_what_it_cannot_hold() {
        // 30 kHz in a 96 kHz file would come back as 18 kHz.
        let input: Vec<f32> = (0..96_000)
            .flat_map(|i| {
                [(std::f64::consts::TAU * 30_000.0 * f64::from(i) / 96_000.0).sin() as f32; 2]
            })
            .collect();
        let out = run(&input, 2.0, 512);
        let loudest = out[12_000..80_000]
            .iter()
            .fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(loudest < 1e-3, "{loudest}");
    }

    #[test]
    fn a_tone_cut_in_two_tracks_joins_without_a_click() {
        let w = std::f64::consts::TAU * 997.0 / 44_100.0;
        let input: Vec<f32> = (0..20_000)
            .flat_map(|i| [(w * f64::from(i)).sin() as f32; 2])
            .collect();
        for cut in [9_990, 9_997, 10_004, 10_011] {
            let (a, b) = input.split_at(cut * CHANNELS);
            let step = 44_100.0 / 48_000.0;
            let mut out = run(a, step, 512);
            let join = out.len() / CHANNELS;
            out.extend(run(b, step, 512));
            let jump = (join - 60..join + 60)
                .map(|i| (out[i * CHANNELS] - out[(i - 1) * CHANNELS]).abs())
                .fold(0.0, f32::max);
            // The second track starts on a whole output frame, so one step may be up to twice the tone's steepest.
            let steepest = (w * step) as f32;
            assert!(
                jump < 2.05 * steepest,
                "cut at {cut}: {jump} against {steepest}"
            );
        }
    }
}
