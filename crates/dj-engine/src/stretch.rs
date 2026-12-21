//! Tempo change with key lock: WSOLA (waveform-similarity overlap-add) time-scaling.
//!
//! Each output hop of `HOP` frames takes a Hann-windowed frame of `2 * HOP` input frames from near its nominal position
//! (`hop index * HOP * tempo`), shifted by up to `TOLERANCE` frames to the offset whose waveform best continues the
//! previous frame. The nominal positions never drift, so the output stays locked to the input's timeline (what the
//! beat-matching needs); only the local alignment moves, by at most `TOLERANCE` frames (5.8 ms at 44.1 kHz).
//!
//! At a tempo of exactly 1 the best offset is always 0 and the windows sum to one: the output is the input.

use crate::CHANNELS;

/// Output frames per hop.
pub const HOP: usize = 1024;
/// The analysis frame, twice the hop: 50% overlap of periodic Hann windows sums to exactly one.
const FRAME: usize = 2 * HOP;
/// How far a frame may move from its nominal position to line up with the previous one.
pub const TOLERANCE: usize = 256;
/// Frames compared when looking for the best offset, and the stride used to compare them.
const COMPARE: usize = HOP;
const COMPARE_STRIDE: usize = 4;
/// The coarse search step; the best coarse offset is then refined frame by frame.
const COARSE: usize = 4;

#[derive(Debug)]
pub struct Wsola {
    window: Vec<f32>,
    /// Input frames, stereo. `input[0]` is input frame `base`. Frames before 0 and after the end read as silence.
    input: Vec<f32>,
    base: i64,
    /// Input frames pushed so far.
    pushed: i64,
    /// Set by [`Self::finish`]: the input's length in frames.
    end: Option<i64>,
    /// The next frame's nominal input position.
    analysis: f64,
    /// Where the previous frame was taken from.
    prev: Option<i64>,
    /// The overlap-add accumulator: `FRAME` stereo frames, the first `HOP` of which complete with the next frame.
    acc: Vec<f32>,
    /// Finished output not yet pulled.
    ready: Vec<f32>,
    ready_read: usize,
    /// Frames still to drop from the front of the output (the pre-roll half frame).
    discard: usize,
    done: bool,
}

impl Default for Wsola {
    fn default() -> Self {
        Self::new()
    }
}

impl Wsola {
    #[must_use]
    pub fn new() -> Self {
        let window = (0..FRAME)
            .map(|n| {
                (0.5 - 0.5 * (2.0 * std::f64::consts::PI * n as f64 / FRAME as f64).cos()) as f32
            })
            .collect();
        Self {
            window,
            input: Vec::new(),
            base: 0,
            pushed: 0,
            end: None,
            // The first frame sits half a frame before the input, so that the output's first hop is complete.
            analysis: f64::NAN,
            prev: None,
            acc: vec![0.0; FRAME * CHANNELS],
            ready: Vec::new(),
            ready_read: 0,
            discard: HOP,
            done: false,
        }
    }

    /// Forgets everything, as after a seek.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn push(&mut self, frames: &[f32]) {
        debug_assert!(self.end.is_none(), "push after finish");
        self.input.extend_from_slice(frames);
        self.pushed += (frames.len() / CHANNELS) as i64;
    }

    /// No more input: the rest plays out, and the output ends where the input does.
    pub fn finish(&mut self) {
        if self.end.is_none() {
            self.end = Some(self.pushed);
        }
    }

    /// True once the input has ended and all of its output has been pulled.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.done && self.ready_read * CHANNELS >= self.ready.len()
    }

    /// Writes up to `out.len() / 2` frames at `tempo` (input frames per output frame; 1.06 plays 6% faster). Returns
    /// the frames written: fewer than asked when it needs more input.
    pub fn pull(&mut self, out: &mut [f32], tempo: f64) -> usize {
        let want = out.len() / CHANNELS;
        let mut written = 0;
        loop {
            let available = self.ready.len() / CHANNELS - self.ready_read;
            let n = available.min(want - written);
            let from = self.ready_read * CHANNELS;
            out[written * CHANNELS..(written + n) * CHANNELS]
                .copy_from_slice(&self.ready[from..from + n * CHANNELS]);
            self.ready_read += n;
            written += n;
            if written == want || !self.hop(tempo) {
                break;
            }
        }
        written
    }

    /// Adds one frame and moves a finished hop to `ready`. False when it needs more input or is done.
    fn hop(&mut self, tempo: f64) -> bool {
        if self.done {
            return false;
        }
        let tempo = tempo.clamp(0.25, 4.0);
        let step = HOP as f64 * tempo;
        if self.analysis.is_nan() {
            self.analysis = -step;
        }
        let target = self.analysis.round() as i64;
        // Every frame this hop may read must be here, unless the input has ended.
        if self.end.is_none() && self.pushed < target + (TOLERANCE + FRAME) as i64 + HOP as i64 {
            return false;
        }

        let pos = match self.prev {
            Some(prev) if prev + HOP as i64 != target => {
                self.best_offset(prev + HOP as i64, target)
            }
            _ => target,
        };
        for i in 0..FRAME {
            let w = self.window[i];
            for c in 0..CHANNELS {
                self.acc[i * CHANNELS + c] += w * self.sample(pos + i as i64, c);
            }
        }

        // The first HOP frames of the accumulator are complete. Output only what maps to input before the end.
        let mut valid = HOP;
        if let Some(end) = self.end {
            let left = (end as f64 - self.analysis) / tempo;
            valid = left.ceil().clamp(0.0, HOP as f64) as usize;
        }
        self.compact_ready();
        let skip = self.discard.min(valid);
        self.discard -= self.discard.min(HOP);
        self.ready
            .extend_from_slice(&self.acc[skip * CHANNELS..valid * CHANNELS]);
        self.acc.copy_within(HOP * CHANNELS.., 0);
        self.acc[HOP * CHANNELS..].fill(0.0);

        if valid < HOP {
            self.done = true;
        }
        self.prev = Some(pos);
        self.analysis += step;
        self.compact_input();
        true
    }

    /// The offset within `TOLERANCE` of `target` whose frame best continues the natural continuation `natural`.
    fn best_offset(&self, natural: i64, target: i64) -> i64 {
        let tol = TOLERANCE as i64;
        let reference: Vec<f32> = (0..COMPARE)
            .step_by(COMPARE_STRIDE)
            .map(|i| self.mono(natural + i as i64))
            .collect();
        let ref_energy: f32 = reference.iter().map(|x| x * x).sum();
        if ref_energy < 1e-9 {
            return target;
        }
        let score = |cand: i64| -> f32 {
            let mut dot = 0.0f32;
            let mut energy = 0.0f32;
            for (k, r) in reference.iter().enumerate() {
                let x = self.mono(cand + (k * COMPARE_STRIDE) as i64);
                dot += x * r;
                energy += x * x;
            }
            if energy < 1e-9 {
                -1.0
            } else {
                dot / energy.sqrt()
            }
        };
        // Coarse search outward from the nominal position, so ties keep the nominal one.
        let mut best = target;
        let mut best_score = score(target);
        let mut d = COARSE as i64;
        while d <= tol {
            for cand in [target + d, target - d] {
                let s = score(cand);
                if s > best_score + 1e-6 {
                    best = cand;
                    best_score = s;
                }
            }
            d += COARSE as i64;
        }
        let around = best;
        for d in 1..COARSE as i64 {
            for cand in [around + d, around - d] {
                if (cand - target).abs() <= tol {
                    let s = score(cand);
                    if s > best_score + 1e-6 {
                        best = cand;
                        best_score = s;
                    }
                }
            }
        }
        best
    }

    fn sample(&self, frame: i64, c: usize) -> f32 {
        if frame < self.base || frame < 0 || self.end.is_some_and(|e| frame >= e) {
            return 0.0;
        }
        let i = (frame - self.base) as usize * CHANNELS + c;
        self.input.get(i).copied().unwrap_or(0.0)
    }

    fn mono(&self, frame: i64) -> f32 {
        self.sample(frame, 0) + self.sample(frame, 1)
    }

    fn compact_input(&mut self) {
        let lowest = (self.analysis.floor() as i64 - TOLERANCE as i64 - 1).min(
            self.prev
                .map_or(i64::MAX, |p| p + HOP as i64 - TOLERANCE as i64 - 1),
        );
        // Past the end of the input the analysis point can run beyond what was pushed.
        let drop = (lowest - self.base).min((self.input.len() / CHANNELS) as i64);
        if drop >= 8192 {
            self.input.drain(..drop as usize * CHANNELS);
            self.base += drop;
        }
    }

    fn compact_ready(&mut self) {
        if self.ready_read > 0 {
            self.ready.drain(..self.ready_read * CHANNELS);
            self.ready_read = 0;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn sine(frames: usize, freq: f64, rate: f64) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let v = (2.0 * std::f64::consts::PI * freq * i as f64 / rate).sin() as f32 * 0.5;
                [v, v]
            })
            .collect()
    }

    fn run(input: &[f32], tempo: f64, chunk: usize) -> Vec<f32> {
        let mut w = Wsola::new();
        let mut out = Vec::new();
        let mut buf = vec![0.0; 2 * 333];
        for piece in input.chunks(chunk * CHANNELS) {
            w.push(piece);
            loop {
                let n = w.pull(&mut buf, tempo);
                out.extend_from_slice(&buf[..n * CHANNELS]);
                if n == 0 {
                    break;
                }
            }
        }
        w.finish();
        while !w.is_done() {
            let n = w.pull(&mut buf, tempo);
            out.extend_from_slice(&buf[..n * CHANNELS]);
        }
        out
    }

    #[test]
    fn any_input_length_plays_out_to_its_end() {
        // The last hop moves the analysis point past the end of the input; compacting then must not drop more
        // frames than there are (found as a panic at the end of a crossfade on the TV emulator).
        for tempo in [0.9, 1.0, 1.06, 1.17] {
            for frames in (8_000..12_000).step_by(61) {
                let out = run(&sine(frames, 440.0, 8_000.0), tempo, 4_096);
                let expected = frames as f64 / tempo;
                let got = (out.len() / CHANNELS) as f64;
                assert!(
                    (got - expected).abs() <= 2.0,
                    "tempo {tempo}, {frames} frames: {got} out"
                );
            }
        }
    }

    #[test]
    fn tempo_one_is_transparent() {
        let input: Vec<f32> = (0..20_000)
            .flat_map(|i| {
                let v = ((i * 7919) % 2000) as f32 / 1000.0 - 1.0;
                [v, -v]
            })
            .collect();
        for chunk in [100, 1024, 5000] {
            let out = run(&input, 1.0, chunk);
            assert_eq!(out.len(), input.len(), "chunk {chunk}");
            let worst = out
                .iter()
                .zip(&input)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0, f32::max);
            assert!(worst < 1e-5, "chunk {chunk}: worst error {worst}");
        }
    }

    #[test]
    fn output_length_is_input_over_tempo() {
        let input = sine(44_100, 440.0, 44_100.0);
        for tempo in [0.92, 1.0, 1.08] {
            let out = run(&input, tempo, 4096);
            let expected = (44_100.0 / tempo).ceil() as usize;
            assert_eq!(out.len() / CHANNELS, expected, "tempo {tempo}");
        }
    }

    /// Zero crossings per second: the pitch. Key lock keeps it while the length changes.
    fn crossings(pcm: &[f32]) -> usize {
        pcm.as_chunks::<CHANNELS>()
            .0
            .iter()
            .map(|f| f[0])
            .collect::<Vec<_>>()
            .windows(2)
            .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
            .count()
    }

    #[test]
    fn keeps_the_pitch() {
        let input = sine(88_200, 440.0, 44_100.0);
        let out = run(&input, 1.06, 4096);
        let seconds = (out.len() / CHANNELS) as f64 / 44_100.0;
        let hz = crossings(&out) as f64 / seconds;
        assert!((hz - 440.0).abs() < 6.0, "pitch {hz} Hz");
    }

    #[test]
    fn stays_on_the_input_timeline() {
        // A click every 0.5 s. At tempo 1.05 the clicks come every 0.5 / 1.05 s, and click n stays within the search
        // tolerance of where it belongs: no drift, however long it runs.
        let rate = 44_100usize;
        let mut input = vec![0.0f32; rate * 20 * CHANNELS];
        for n in 0..40 {
            let at = n * rate / 2;
            for k in 0..64 {
                let v = if k % 2 == 0 { 0.9 } else { -0.9 };
                input[(at + k) * CHANNELS] = v;
                input[(at + k) * CHANNELS + 1] = v;
            }
        }
        let tempo = 1.05;
        let out = run(&input, tempo, 4096);
        let mono: Vec<f32> = out
            .as_chunks::<CHANNELS>()
            .0
            .iter()
            .map(|f| f[0].abs())
            .collect();
        for n in [1usize, 10, 25, 38] {
            let expected = (n * rate / 2) as f64 / tempo;
            let lo = (expected as usize).saturating_sub(TOLERANCE + 64);
            let hi = (expected as usize + TOLERANCE + 64).min(mono.len());
            let peak = mono[lo..hi].iter().copied().fold(0.0, f32::max);
            assert!(peak > 0.3, "click {n} not near {expected}");
        }
    }
}
