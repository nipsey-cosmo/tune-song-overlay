//! Streaming resampler from a tap's own rate (44.1, 48, 96 kHz…) to 16 kHz.
//!
//! A polyphase windowed-sinc filter (Kaiser window). The output rate over the input rate is
//! reduced to `up / down`, and each output sample is one dot product of the newest input
//! samples with one phase of the filter. Standard rates give at most a few hundred phases,
//! so the timing is exact. A rate with more than `MAX_PHASES` phases takes the nearest
//! phase below, which is still far below what YAMNet and Shazam can hear.
//!
//! Both YAMNet (mel bands to 7.5 kHz) and the Shazam signature (peaks to ~5.5 kHz) read
//! this audio, so the passband is flat to 7 kHz and the stopband starts at 8 kHz, the
//! output Nyquist, at `STOP_DB` down. Everything is allocated in `new`; `process` never
//! allocates, locks or blocks, so it can run in the Core Audio IO callback.

use std::f64::consts::PI;

/// Flat up to here.
const PASS_HZ: f64 = 7_000.0;
/// Nothing above here gets through.
const STOP_HZ: f64 = 8_000.0;
/// Stopband attenuation.
const STOP_DB: f64 = 90.0;
/// Above this many phases, the phase is rounded down (see the module comment).
const MAX_PHASES: usize = 1024;

pub struct Resampler {
    /// `phases` filters of `taps` coefficients each, oldest input sample first.
    coefs: Vec<f32>,
    taps: usize,
    phases: usize,
    up: u64,
    down: u64,
    /// The last `taps` input samples, written twice, so they're always one contiguous
    /// slice: `hist[pos..pos + taps]`, oldest first.
    hist: Vec<f32>,
    pos: usize,
    /// Input samples still to read before the next output sample.
    wait: u64,
    /// The next output sample's time between two input samples, in 1/`up` units.
    frac: u64,
}

impl Resampler {
    /// A resampler from `from` Hz to `to` Hz. `to` is at most 16 kHz in Tune, so the
    /// filter cutoff is fixed by `PASS_HZ` and `STOP_HZ`, or by the input's own Nyquist
    /// when the input rate is lower.
    pub fn new(from: u32, to: u32) -> Self {
        let g = gcd(u64::from(from), u64::from(to));
        let (up, down) = (u64::from(to) / g, u64::from(from) / g);
        let phases = (up as usize).min(MAX_PHASES);
        let fin = f64::from(from);

        // Band edges, scaled down if either rate's Nyquist is below 8 kHz.
        let nyquist = f64::from(from.min(to)) / 2.0;
        let scale = (nyquist / STOP_HZ).min(1.0);
        let (pass, stop) = (PASS_HZ * scale, STOP_HZ * scale);
        let cutoff = (pass + stop) / 2.0;

        // Kaiser's formulas for the length and the window shape.
        let width = (stop - pass) / fin; // transition, in cycles per input sample
        let taps = ((STOP_DB - 7.95) / (14.36 * width)).ceil() as usize + 1;
        let beta = 0.1102 * (STOP_DB - 8.7);

        // The prototype runs at `phases` times the input rate. Phase p's tap k is
        // prototype sample p + k * phases.
        let len = taps * phases;
        let center = (len - 1) as f64 / 2.0;
        let fc = cutoff / (fin * phases as f64); // cycles per prototype sample
        let i0_beta = bessel_i0(beta);
        let mut proto: Vec<f64> = (0..len)
            .map(|n| {
                let t = n as f64 - center;
                let sinc = if t == 0.0 {
                    2.0 * fc
                } else {
                    (2.0 * PI * fc * t).sin() / (PI * t)
                };
                let r = t / center;
                let window = bessel_i0(beta * (1.0 - r * r).max(0.0).sqrt()) / i0_beta;
                sinc * window
            })
            .collect();
        // Each phase must have a DC gain of exactly 1, so a constant stays a constant.
        let mut coefs = vec![0.0f32; len];
        for p in 0..phases {
            let sum: f64 = (0..taps).map(|k| proto[p + k * phases]).sum();
            for k in 0..taps {
                proto[p + k * phases] /= sum;
                // Reversed: coefficient 0 meets the oldest sample in `hist`.
                coefs[p * taps + (taps - 1 - k)] = proto[p + k * phases] as f32;
            }
        }

        Self {
            coefs,
            taps,
            phases,
            up,
            down,
            hist: vec![0.0; taps * 2],
            pos: 0,
            wait: 1,
            frac: 0,
        }
    }

    /// Feeds input samples and hands each output sample to `out`, as soon as it's due.
    /// The output is the same whatever the block sizes are.
    pub fn process(&mut self, input: impl IntoIterator<Item = f32>, mut out: impl FnMut(f32)) {
        let taps = self.taps;
        for x in input {
            // Write the sample twice and move the window one on.
            self.hist[self.pos] = x;
            self.hist[self.pos + taps] = x;
            self.pos = (self.pos + 1) % taps;
            self.wait -= 1;
            while self.wait == 0 {
                let phase = (self.frac as usize * self.phases) / self.up as usize;
                let coefs = &self.coefs[phase * taps..(phase + 1) * taps];
                let window = &self.hist[self.pos..self.pos + taps];
                out(dot(coefs, window));
                // The next output sample is `down / up` input samples later.
                self.frac += self.down;
                self.wait = self.frac / self.up;
                self.frac %= self.up;
            }
        }
    }

    /// Delay from input to output, in input samples. Only tests use it.
    #[cfg(test)]
    fn delay(&self) -> f64 {
        (self.taps - 1) as f64 / 2.0
    }
}

/// Four running sums, so the compiler can vectorise the loop.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = [0.0f32; 4];
    let (ca, ra) = a.as_chunks::<4>();
    let (cb, rb) = b.as_chunks::<4>();
    for (x, y) in ca.iter().zip(cb) {
        for i in 0..4 {
            acc[i] += x[i] * y[i];
        }
    }
    let tail: f32 = ra.iter().zip(rb).map(|(x, y)| x * y).sum();
    acc[0] + acc[1] + acc[2] + acc[3] + tail
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// The modified Bessel function I0, by its power series (enough terms for beta < 20).
fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    let q = x * x / 4.0;
    for k in 1..50 {
        term *= q / (k * k) as f64;
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: u32 = 16_000;

    fn sine(rate: u32, hz: f64, secs: f64) -> Vec<f32> {
        let n = (f64::from(rate) * secs) as usize;
        (0..n)
            .map(|i| (0.5 * (2.0 * PI * hz * i as f64 / f64::from(rate)).sin()) as f32)
            .collect()
    }

    fn run(r: &mut Resampler, input: &[f32]) -> Vec<f32> {
        let mut out = Vec::new();
        r.process(input.iter().copied(), |y| out.push(y));
        out
    }

    /// Amplitude of the `hz` component (Goertzel), over the steady part of `x`.
    fn amplitude(x: &[f32], rate: u32, hz: f64) -> f64 {
        let x = &x[x.len() / 4..];
        let w = 2.0 * PI * hz / f64::from(rate);
        let (mut s1, mut s2) = (0.0f64, 0.0f64);
        for &v in x {
            let s0 = f64::from(v) + 2.0 * w.cos() * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        let power = s1 * s1 + s2 * s2 - 2.0 * w.cos() * s1 * s2;
        2.0 * power.max(0.0).sqrt() / x.len() as f64
    }

    fn db(ratio: f64) -> f64 {
        20.0 * ratio.log10()
    }

    #[test]
    fn makes_one_output_sample_per_input_period() {
        for rate in [
            8_000, 11_025, 16_000, 22_050, 44_100, 48_000, 88_200, 96_000, 192_000,
        ] {
            let mut r = Resampler::new(rate, OUT);
            let out = run(&mut r, &vec![0.0; rate as usize * 3]);
            assert!(
                (out.len() as i64 - 3 * OUT as i64).abs() <= 1,
                "{rate}: {} samples",
                out.len()
            );
        }
    }

    #[test]
    fn a_tone_keeps_its_pitch_and_level() {
        for rate in [44_100, 48_000, 96_000] {
            for hz in [100.0, 1_000.0, 5_500.0, 7_000.0] {
                let mut r = Resampler::new(rate, OUT);
                let out = run(&mut r, &sine(rate, hz, 2.0));
                let gain = amplitude(&out, OUT, hz) / 0.5;
                eprintln!("{rate} Hz in, {hz} Hz tone: {:+.4} dB", db(gain));
                assert!(db(gain).abs() < 0.05, "{rate}/{hz}: {:.4} dB", db(gain));
            }
        }
    }

    #[test]
    fn tones_above_8_khz_dont_alias_into_the_output() {
        for rate in [44_100, 48_000, 96_000] {
            for hz in [8_500.0, 9_000.0, 12_000.0, 15_000.0, 20_000.0] {
                let mut r = Resampler::new(rate, OUT);
                let out = run(&mut r, &sine(rate, hz, 2.0));
                // The alias of `hz` at 16 kHz.
                let alias = (hz % 16_000.0).min(16_000.0 - hz % 16_000.0);
                let gain = amplitude(&out, OUT, alias) / 0.5;
                eprintln!(
                    "{rate} Hz in, {hz} Hz tone: alias at {alias} Hz {:.1} dB",
                    db(gain)
                );
                assert!(db(gain) < -80.0, "{rate}/{hz}: {:.1} dB", db(gain));
            }
        }
    }

    #[test]
    fn the_output_lines_up_with_the_input_after_the_filter_delay() {
        // A 1 kHz tone at 48 kHz in: the output at 16 kHz matches the tone, delayed.
        let (rate, hz) = (48_000, 1_000.0);
        let mut r = Resampler::new(rate, OUT);
        let delay = r.delay() / f64::from(rate);
        let out = run(&mut r, &sine(rate, hz, 1.0));
        let worst = out[out.len() / 2..]
            .iter()
            .enumerate()
            .map(|(i, &y)| {
                let t = (i + out.len() / 2) as f64 / f64::from(OUT) - delay;
                (f64::from(y) - 0.5 * (2.0 * PI * hz * t).sin()).abs()
            })
            .fold(0.0, f64::max);
        assert!(worst < 1e-3, "worst error {worst}");
    }

    #[test]
    fn block_sizes_dont_change_the_output() {
        let input = sine(44_100, 1_234.0, 0.5);
        let whole = run(&mut Resampler::new(44_100, OUT), &input);
        let mut r = Resampler::new(44_100, OUT);
        let mut parts = Vec::new();
        let mut rest = &input[..];
        for size in [1, 7, 512, 3, 4096, 1].iter().cycle() {
            if rest.is_empty() {
                break;
            }
            let (block, tail) = rest.split_at((*size).min(rest.len()));
            parts.extend(run(&mut r, block));
            rest = tail;
        }
        assert_eq!(whole, parts);
    }

    #[test]
    fn a_constant_stays_constant() {
        let mut r = Resampler::new(44_100, OUT);
        let out = run(&mut r, &vec![0.25; 44_100]);
        assert!(out[out.len() / 2..].iter().all(|y| (y - 0.25).abs() < 1e-5));
    }

    #[test]
    fn an_odd_rate_with_too_many_phases_still_works() {
        // 44_101 / 16_000 needs 16_000 phases; it uses MAX_PHASES.
        let mut r = Resampler::new(44_101, OUT);
        assert_eq!(r.phases, MAX_PHASES);
        let out = run(&mut r, &sine(44_101, 1_000.0, 2.0));
        let gain = amplitude(&out, OUT, 1_000.0) / 0.5;
        assert!(db(gain).abs() < 0.05);
    }
}
