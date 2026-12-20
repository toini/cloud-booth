//! A DJ mixer's 3-band EQ, built as an isolator: a tree of 4th-order Linkwitz-Riley crossovers splits the signal at
//! 200 Hz and 2.5 kHz into low, mid and high, each band gets its own gain, and the bands are summed. The low band also
//! goes through the 2.5 kHz crossover's allpass, so the three bands are in phase and sum to a flat magnitude; a gain of
//! 0 kills a band. While every gain is 1 the filters are bypassed and the output is the input, bit for bit; leaving or
//! returning to flat cross-fades between the two over a few milliseconds.

use crate::CHANNELS;

const LOW_SPLIT_HZ: f64 = 200.0;
const HIGH_SPLIT_HZ: f64 = 2_500.0;
/// Gain changes glide over this many frames, so a knob turn does not click.
const SMOOTH_FRAMES: f32 = 256.0;

/// Band gains, linear: 1 is flat, 0 kills the band.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EqGains {
    pub low: f32,
    pub mid: f32,
    pub high: f32,
}

impl EqGains {
    pub const FLAT: Self = Self {
        low: 1.0,
        mid: 1.0,
        high: 1.0,
    };

    /// From decibels; anything at or below -60 dB is a kill.
    #[must_use]
    pub fn from_db(low: f32, mid: f32, high: f32) -> Self {
        let lin = |db: f32| {
            if db <= -60.0 {
                0.0
            } else {
                10f32.powf(db / 20.0)
            }
        };
        Self {
            low: lin(low),
            mid: lin(mid),
            high: lin(high),
        }
    }
}

impl Default for EqGains {
    fn default() -> Self {
        Self::FLAT
    }
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Low,
    High,
    All,
}

#[derive(Clone, Copy, Debug, Default)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    /// RBJ cookbook low-pass, high-pass or all-pass, Butterworth Q.
    fn new(rate: f64, freq: f64, kind: Kind) -> Self {
        let w0 = 2.0 * std::f64::consts::PI * freq / rate;
        let alpha = w0.sin() / (2.0 * std::f64::consts::FRAC_1_SQRT_2);
        let cos = w0.cos();
        let a0 = 1.0 + alpha;
        let (b0, b1, b2) = match kind {
            Kind::High => ((1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0),
            Kind::Low => ((1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0),
            Kind::All => (1.0 - alpha, -2.0 * cos, 1.0 + alpha),
        };
        Self {
            b0: (b0 / a0) as f32,
            b1: (b1 / a0) as f32,
            b2: (b2 / a0) as f32,
            a1: (-2.0 * cos / a0) as f32,
            a2: ((1.0 - alpha) / a0) as f32,
            z1: 0.0,
            z2: 0.0,
        }
    }

    /// Transposed direct form II.
    fn run(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// Linkwitz-Riley 4th order: two Butterworth biquads in series.
#[derive(Clone, Copy, Debug, Default)]
struct Lr4([Biquad; 2]);

impl Lr4 {
    fn new(rate: f64, freq: f64, kind: Kind) -> Self {
        let b = Biquad::new(rate, freq, kind);
        Self([b, b])
    }

    fn run(&mut self, x: f32) -> f32 {
        let y = self.0[0].run(x);
        self.0[1].run(y)
    }
}

/// One channel's crossover tree.
#[derive(Clone, Copy, Debug)]
struct Bands {
    low: Lr4,
    rest: Lr4,
    mid: Lr4,
    high: Lr4,
    /// Puts the low band through the same phase shift the 2.5 kHz split gives mid and high.
    low_phase: Biquad,
}

impl Bands {
    fn new(rate: f64) -> Self {
        Self {
            low: Lr4::new(rate, LOW_SPLIT_HZ, Kind::Low),
            rest: Lr4::new(rate, LOW_SPLIT_HZ, Kind::High),
            mid: Lr4::new(rate, HIGH_SPLIT_HZ, Kind::Low),
            high: Lr4::new(rate, HIGH_SPLIT_HZ, Kind::High),
            low_phase: Biquad::new(rate, HIGH_SPLIT_HZ, Kind::All),
        }
    }

    fn run(&mut self, x: f32, g: EqGains) -> f32 {
        let low = self.low_phase.run(self.low.run(x));
        let rest = self.rest.run(x);
        let mid = self.mid.run(rest);
        let high = self.high.run(rest);
        g.low * low + g.mid * mid + g.high * high
    }
}

#[derive(Clone, Debug)]
pub struct Eq {
    bands: [Bands; CHANNELS],
    current: EqGains,
    target: EqGains,
    /// 0 = bypassed, 1 = filtered; glides between the two.
    wet: f32,
}

impl Eq {
    #[must_use]
    pub fn new(rate: u32) -> Self {
        Self {
            bands: [Bands::new(f64::from(rate)); CHANNELS],
            current: EqGains::FLAT,
            target: EqGains::FLAT,
            wet: 0.0,
        }
    }

    pub fn set(&mut self, gains: EqGains) {
        self.target = gains;
    }

    #[must_use]
    pub fn gains(&self) -> EqGains {
        self.target
    }

    /// Filters stereo frames in place.
    pub fn process(&mut self, frames: &mut [f32]) {
        for frame in frames.as_chunks_mut::<CHANNELS>().0 {
            self.step();
            let g = self.current;
            for (c, sample) in frame.iter_mut().enumerate() {
                let x = *sample;
                // The filters always run, so that leaving flat starts from settled state.
                let y = self.bands[c].run(x, g);
                if self.wet > 0.0 {
                    *sample = x + self.wet * (y - x);
                }
            }
        }
    }

    fn step(&mut self) {
        let step = 1.0 / SMOOTH_FRAMES;
        let glide = |cur: &mut f32, target: f32| {
            if (target - *cur).abs() <= step {
                *cur = target;
            } else {
                *cur += step * (target - *cur).signum();
            }
        };
        glide(&mut self.current.low, self.target.low);
        glide(&mut self.current.mid, self.target.mid);
        glide(&mut self.current.high, self.target.high);
        let wet = if self.target == EqGains::FLAT && self.current == EqGains::FLAT {
            0.0
        } else {
            1.0
        };
        glide(&mut self.wet, wet);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stretch::tests::sine;

    fn rms(pcm: &[f32]) -> f32 {
        (pcm.iter().map(|x| x * x).sum::<f32>() / pcm.len() as f32).sqrt()
    }

    /// The level of a sine at `freq` after the EQ, relative to before, measured after the filters settle.
    fn response(freq: f64, gains: EqGains) -> f32 {
        let mut eq = Eq::new(48_000);
        eq.set(gains);
        let input = sine(48_000, freq, 48_000.0);
        let mut out = input.clone();
        eq.process(&mut out);
        rms(&out[24_000..]) / rms(&input[24_000..])
    }

    #[test]
    fn flat_is_the_input() {
        let input = sine(4_800, 1_000.0, 48_000.0);
        let mut out = input.clone();
        Eq::new(48_000).process(&mut out);
        assert_eq!(out, input);
    }

    #[test]
    fn bands_sum_to_a_flat_response() {
        // With every gain at the same value the bands sum to that gain at any frequency (allpass in phase).
        for freq in [50.0, 200.0, 1_000.0, 2_500.0, 10_000.0] {
            let r = response(
                freq,
                EqGains {
                    low: 0.5,
                    mid: 0.5,
                    high: 0.5,
                },
            );
            assert!((r - 0.5).abs() < 0.01, "{freq} Hz: {r}");
        }
    }

    #[test]
    fn a_kill_removes_its_band() {
        let kill_low = EqGains {
            low: 0.0,
            ..EqGains::FLAT
        };
        assert!(response(40.0, kill_low) < 0.05, "40 Hz with the low killed");
        assert!(
            response(8_000.0, kill_low) > 0.95,
            "8 kHz with the low killed"
        );

        let kill_high = EqGains {
            high: 0.0,
            ..EqGains::FLAT
        };
        assert!(
            response(12_000.0, kill_high) < 0.1,
            "12 kHz with the high killed"
        );
        assert!(
            response(60.0, kill_high) > 0.95,
            "60 Hz with the high killed"
        );

        let kill_mid = EqGains {
            mid: 0.0,
            ..EqGains::FLAT
        };
        assert!(
            response(700.0, kill_mid) < 0.3,
            "700 Hz with the mid killed"
        );
    }

    #[test]
    fn decibels() {
        let g = EqGains::from_db(-6.0, 0.0, -80.0);
        assert!((g.low - 0.501).abs() < 0.001);
        assert!((g.mid - 1.0).abs() < f32::EPSILON);
        assert!(g.high.abs() < f32::EPSILON);
    }
}
