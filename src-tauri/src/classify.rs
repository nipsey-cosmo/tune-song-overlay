//! Music classifier (DESIGN.md §5.3): YAMNet, run on this machine. No audio leaves it.
//!
//! `models/yamnet.onnx` comes from Google's official weights (`scripts/yamnet_to_onnx.py`,
//! licence in `models/yamnet-LICENSE.txt`). It takes one log-mel patch, which `log_mel`
//! makes the way YAMNet's own `features.py` does.

use std::sync::Arc;

use anyhow::Context;
use ort::session::Session;
use ort::value::Tensor;
use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

use crate::audio::SAMPLE_RATE;

/// A 25 ms window each 10 ms, in samples.
const WINDOW: usize = 400;
const HOP: usize = 160;
const FFT_SIZE: usize = 512;
const BINS: usize = FFT_SIZE / 2 + 1;
const BANDS: usize = 64;
/// The mel bands cover this range, in Hz.
const MEL_RANGE: (f32, f32) = (125.0, 7500.0);
/// Added before the log, so silence is finite.
const LOG_OFFSET: f32 = 0.001;
/// Frames in one patch (0.96 s).
const FRAMES: usize = 96;
/// Samples in one patch (0.975 s).
const PATCH_SAMPLES: usize = WINDOW + (FRAMES - 1) * HOP;
/// "Music" in YAMNet's 521 classes (`yamnet_class_map.csv`).
const MUSIC: usize = 132;

pub struct Yamnet {
    session: Session,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    /// The weight of each FFT bin in each mel band.
    mel: Vec<[f32; BANDS]>,
}

impl Yamnet {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            session: session().context("couldn't load the YAMNet model")?,
            fft: FftPlanner::new().plan_fft_forward(FFT_SIZE),
            // Periodic Hann, as tf.signal.stft uses.
            window: (0..WINDOW)
                .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / WINDOW as f32).cos())
                .collect(),
            mel: mel_weights(),
        })
    }

    /// The Music score (0 to 1) of the last `PATCH_SAMPLES` of 16 kHz mono audio.
    pub fn music(&mut self, samples: &[f32]) -> anyhow::Result<f32> {
        let start = samples
            .len()
            .checked_sub(PATCH_SAMPLES)
            .context("less than one patch of audio")?;
        let patch = Tensor::from_array(([1, 1, FRAMES, BANDS], self.log_mel(&samples[start..])))?;
        let outputs = self.session.run(ort::inputs![patch])?;
        let (_, scores) = outputs[0].try_extract_tensor::<f32>()?;
        scores
            .get(MUSIC)
            .copied()
            .context("the model gave no Music score")
    }

    /// One row of `BANDS` log-mel values for each frame.
    fn log_mel(&self, samples: &[f32]) -> Vec<f32> {
        let mut buf = vec![Complex::default(); FFT_SIZE];
        let mut out = Vec::with_capacity(FRAMES * BANDS);
        for frame in samples.windows(WINDOW).step_by(HOP) {
            // The window is shorter than the FFT: the rest stays zero.
            buf.fill(Complex::default());
            for (c, (s, w)) in buf.iter_mut().zip(frame.iter().zip(&self.window)) {
                *c = Complex::new(s * w, 0.0);
            }
            self.fft.process(&mut buf);
            let mut bands = [0.0f32; BANDS];
            // `mel` has BINS rows, so this reads only the first half of the FFT.
            for (c, weights) in buf.iter().zip(&self.mel) {
                let magnitude = c.norm();
                for (band, weight) in bands.iter_mut().zip(weights) {
                    *band += magnitude * weight;
                }
            }
            out.extend(bands.iter().map(|b| (b + LOG_OFFSET).ln()));
        }
        out
    }
}

fn session() -> ort::Result<Session> {
    // One thread: a patch takes a few ms, and a thread pool would spin while it waits.
    Session::builder()?
        .with_intra_threads(1)?
        .commit_from_memory(include_bytes!("../models/yamnet.onnx"))
}

/// As `tf.signal.linear_to_mel_weight_matrix`: triangles side by side on the HTK mel scale.
fn mel_weights() -> Vec<[f32; BANDS]> {
    let mel = |hz: f32| 1127.0 * (1.0 + hz / 700.0).ln();
    let (low, high) = (mel(MEL_RANGE.0), mel(MEL_RANGE.1));
    // BANDS triangles have BANDS + 2 edges.
    let edge = |i: usize| low + (high - low) * i as f32 / (BANDS + 1) as f32;
    (0..BINS)
        .map(|bin| {
            let m = mel(bin as f32 * SAMPLE_RATE as f32 / FFT_SIZE as f32);
            std::array::from_fn(|band| {
                let (left, centre, right) = (edge(band), edge(band + 1), edge(band + 2));
                ((m - left) / (centre - left))
                    .min((right - m) / (right - centre))
                    .max(0.0)
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference values come from a numpy port of YAMNet's `features.py`, on the same
    /// two tones (frame 50 of the patch).
    #[test]
    fn log_mel_matches_yamnets_own_features() {
        let tone = |hz: f64, i: usize| (std::f64::consts::TAU * hz * i as f64 / 16_000.0).sin();
        let samples: Vec<f32> = (0..PATCH_SAMPLES)
            .map(|i| (0.5 * tone(440.0, i) + 0.25 * tone(1000.0, i)) as f32)
            .collect();
        let mel = Yamnet::new().unwrap().log_mel(&samples);
        assert_eq!(mel.len(), FRAMES * BANDS);
        for (band, want) in [
            (0, -4.1887),
            (10, 1.7897),
            (13, -1.899),
            (20, 3.3887),
            (40, -6.6292),
            (63, -6.8895),
        ] {
            let got = mel[50 * BANDS + band];
            assert!((got - want).abs() < 0.05, "band {band}: {got}, not {want}");
        }
    }

    #[test]
    fn silence_is_not_music() {
        let mut yamnet = Yamnet::new().unwrap();
        assert!(yamnet.music(&[0.0; PATCH_SAMPLES]).unwrap() < 0.1);
        assert!(yamnet.music(&[0.0; PATCH_SAMPLES - 1]).is_err());
    }

    /// Needs a real song in `TUNE_TEST_PCM` (see CLAUDE.md); skipped without it.
    /// Run with `cargo test classify -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn a_real_song_is_music() {
        let Some(samples) = crate::audio::test_pcm() else {
            return;
        };
        let mut yamnet = Yamnet::new().unwrap();
        let patches = samples.as_chunks::<PATCH_SAMPLES>().0.iter();
        let scores: Vec<f32> = patches.map(|patch| yamnet.music(patch).unwrap()).collect();
        eprintln!("music score of each patch: {scores:.2?}");
        assert!(scores.iter().sum::<f32>() / scores.len() as f32 >= 0.5);
    }
}
