//! The Shazam signature: the fingerprint that leaves the machine instead of audio.
//!
//! Adapted from SongRec (https://github.com/marin-m/SongRec, GPL-3.0) by Marin Moulinier:
//! `fingerprinting/algorithm.rs` and `fingerprinting/signature_format.rs`. Changes: it
//! reads samples from memory, computes the Hanning window instead of a table, uses
//! `rustfft` directly, and only encodes.

use std::sync::Arc;

use base64::Engine;
use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

use crate::audio::SAMPLE_RATE;

const FFT_SIZE: usize = 2048;
const BINS: usize = FFT_SIZE / 2 + 1;
/// A new FFT pass starts every 128 samples.
const HOP: usize = 128;
/// Both rings below keep the last 256 passes.
const RING: i32 = 256;

struct Peak {
    /// FFT pass (time) of the peak.
    pass: u32,
    magnitude: u16,
    /// FFT bin (frequency) × 64, corrected with the two bins next to it.
    bin: u16,
}

pub struct Signature {
    samples: u32,
    /// Peaks in the 250–520, 520–1450, 1450–3500 and 3500–5500 Hz bands.
    bands: [Vec<Peak>; 4],
}

impl Signature {
    /// `None` if the audio has no peaks (silence), so there is nothing to look up.
    pub fn from_samples(samples: &[f32]) -> Option<Self> {
        let mut gen = Generator::new();
        for chunk in samples.as_chunks::<HOP>().0 {
            gen.push(chunk);
        }
        gen.bands.iter().any(|b| !b.is_empty()).then_some(Self {
            samples: samples.len() as u32,
            bands: gen.bands,
        })
    }

    pub fn duration_ms(&self) -> u32 {
        (self.samples as f32 / SAMPLE_RATE as f32 * 1000.0) as u32
    }

    pub fn to_uri(&self) -> String {
        format!(
            "data:audio/vnd.shazam.sig;base64,{}",
            base64::prelude::BASE64_STANDARD.encode(self.to_bytes())
        )
    }

    fn to_bytes(&self) -> Vec<u8> {
        // One chunk per band that has peaks: ID, size, peaks, padding to 4 bytes.
        let mut chunks = Vec::new();
        for (band, peaks) in self.bands.iter().enumerate() {
            if peaks.is_empty() {
                continue;
            }
            let mut data = Vec::new();
            let mut last = 0;
            for p in peaks {
                // A pass is stored as a 1-byte step from the last one; 0xff resets it.
                if p.pass - last >= 255 {
                    data.push(0xff);
                    data.extend(p.pass.to_le_bytes());
                    last = p.pass;
                }
                data.push((p.pass - last) as u8);
                data.extend(p.magnitude.to_le_bytes());
                data.extend(p.bin.to_le_bytes());
                last = p.pass;
            }
            chunks.extend((0x6003_0040 + band as u32).to_le_bytes());
            chunks.extend((data.len() as u32).to_le_bytes());
            chunks.extend(data);
            chunks.resize(chunks.len().next_multiple_of(4), 0);
        }

        // Size of everything after the 48-byte header.
        let size = (8 + chunks.len()) as u32;
        let header: [u32; 14] = [
            0xcafe_2580, // magic
            0,           // CRC-32 of everything after this field, set below
            size,
            0x9411_9c00, // magic
            0,
            0,
            0,
            3 << 27, // sample rate ID: 16 kHz
            0,
            0,
            self.samples + (SAMPLE_RATE as f32 * 0.24) as u32,
            (15 << 19) + 0x40000,
            // The 48-byte header ends here. A first chunk with no data repeats the size.
            0x4000_0000,
            size,
        ];
        let mut out: Vec<u8> = header.iter().flat_map(|w| w.to_le_bytes()).collect();
        out.extend(chunks);
        let crc = crc32fast::hash(&out[8..]);
        out[4..8].copy_from_slice(&crc.to_le_bytes());
        out
    }
}

struct Generator {
    /// The last 2048 samples as 16-bit values, which is what SongRec works on.
    samples: [i16; FFT_SIZE],
    window: Vec<f32>,
    fft: Arc<dyn Fft<f32>>,
    buf: Vec<Complex<f32>>,
    /// Magnitudes of the last 256 FFT passes. Pass `n` is at index `n % 256`.
    ffts: Vec<[f32; BINS]>,
    /// The same, with each peak spread over nearby bins and earlier passes.
    spread: Vec<[f32; BINS]>,
    /// FFT passes done.
    passes: u32,
    bands: [Vec<Peak>; 4],
}

/// Ring index of the pass `offset` passes away from pass `passes`.
fn at(passes: u32, offset: i32) -> usize {
    (passes as i32 + offset).rem_euclid(RING) as usize
}

impl Generator {
    fn new() -> Self {
        Self {
            samples: [0; FFT_SIZE],
            // numpy.hanning(2050) without its two zero end points, as in SongRec's table.
            window: (1..=FFT_SIZE)
                .map(|n| {
                    let x = std::f64::consts::TAU * n as f64 / (FFT_SIZE + 1) as f64;
                    (0.5 - 0.5 * x.cos()) as f32
                })
                .collect(),
            fft: FftPlanner::new().plan_fft_forward(FFT_SIZE),
            buf: vec![Complex::default(); FFT_SIZE],
            ffts: vec![[0.0; BINS]; RING as usize],
            spread: vec![[0.0; BINS]; RING as usize],
            passes: 0,
            bands: Default::default(),
        }
    }

    /// Takes the next `HOP` samples.
    fn push(&mut self, chunk: &[f32; HOP]) {
        let pos = self.passes as usize * HOP % FFT_SIZE;
        for (slot, s) in self.samples[pos..pos + HOP].iter_mut().zip(chunk) {
            // The mix of several apps can go over 1.0; `as` saturates.
            *slot = (s * 32768.0) as i16;
        }

        // FFT of the last 2048 samples, oldest first, under the Hanning window.
        let oldest = pos + HOP;
        for (i, c) in self.buf.iter_mut().enumerate() {
            let s = f32::from(self.samples[(oldest + i) % FFT_SIZE]);
            *c = Complex::new(s * self.window[i], 0.0);
        }
        self.fft.process(&mut self.buf);
        let now = at(self.passes, 0);
        for (out, c) in self.ffts[now].iter_mut().zip(&self.buf) {
            *out = (c.norm_sqr() / (1 << 17) as f32).max(1e-10);
        }

        // Spread each value over the two bins below it, then over three earlier passes.
        let mut spread = self.ffts[now];
        for bin in 0..BINS - 2 {
            spread[bin] = spread[bin].max(spread[bin + 1]).max(spread[bin + 2]);
        }
        self.spread[now] = spread;
        for back in [1, 3, 6] {
            let former = &mut self.spread[at(self.passes, -back)];
            for (f, s) in former.iter_mut().zip(&spread) {
                *f = f.max(*s);
            }
        }

        self.passes += 1;
        if self.passes >= 46 {
            self.find_peaks();
        }
    }

    /// Looks for peaks in the pass from 46 passes ago: by now, later passes have spread
    /// into its neighbours.
    fn find_peaks(&mut self) {
        let Self {
            ffts,
            spread,
            bands,
            passes,
            ..
        } = self;
        let fft = &ffts[at(*passes, -46)];
        let around = &spread[at(*passes, -49)];

        for bin in 10..=1014usize {
            let v = fft[bin];
            // Loud enough, and a maximum in frequency...
            if v < 1.0 / 64.0 || v < around[bin - 1] {
                continue;
            }
            let mut max = 0.0f32;
            for offset in [-10, -7, -4, -3, 1, 2, 5, 8] {
                max = max.max(around[(bin as i32 + offset) as usize]);
            }
            if v <= max {
                continue;
            }
            // ...and in time.
            for offset in [
                -53, -45, 165, 172, 179, 186, 193, 200, 214, 221, 228, 235, 242, 249,
            ] {
                max = max.max(spread[at(*passes, offset)][bin - 1]);
            }
            if v <= max {
                continue;
            }

            let magnitude = |x: f32| x.ln().max(1.0 / 64.0) * 1477.3 + 6144.0;
            let (before, peak, after) = (
                magnitude(fft[bin - 1]),
                magnitude(v),
                magnitude(fft[bin + 1]),
            );
            // Never negative: the checks above make `v` the largest of the three. If it
            // is 0, the division gives NaN, and `as i32` turns that into 0.
            let variation = peak * 2.0 - before - after;
            debug_assert!(variation >= 0.0);
            let corrected = (bin as i32 * 64 + ((after - before) * 32.0 / variation) as i32) as u16;

            let hz = f32::from(corrected) * (SAMPLE_RATE as f32 / 2.0 / 1024.0 / 64.0);
            let band = match hz as u32 {
                250..=519 => 0,
                520..=1449 => 1,
                1450..=3499 => 2,
                3500..=5500 => 3,
                _ => continue,
            };
            bands[band].push(Peak {
                pass: *passes - 46,
                magnitude: peak as u16,
                bin: corrected,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, secs: u32) -> Vec<f32> {
        (0..SAMPLE_RATE * secs)
            .map(|i| 0.5 * (std::f32::consts::TAU * hz * i as f32 / SAMPLE_RATE as f32).sin())
            .collect()
    }

    fn u32_at(b: &[u8], i: usize) -> u32 {
        u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
    }

    #[test]
    fn a_tone_makes_its_loudest_peak_at_its_frequency() {
        // 997 Hz is between two FFT bins, so this also checks the bin correction.
        let sig = Signature::from_samples(&tone(997.0, 3)).unwrap();
        let (band, peak) = sig
            .bands
            .iter()
            .enumerate()
            .flat_map(|(band, peaks)| peaks.iter().map(move |p| (band, p)))
            .max_by_key(|(_, p)| p.magnitude)
            .unwrap();
        let hz = f32::from(peak.bin) * 8000.0 / 1024.0 / 64.0;
        assert_eq!(band, 1);
        assert!((hz - 997.0).abs() < 1.0, "{hz}");
        assert_eq!(sig.duration_ms(), 3000);
    }

    #[test]
    fn silence_has_no_signature() {
        assert!(Signature::from_samples(&vec![0.0; SAMPLE_RATE as usize * 2]).is_none());
    }

    #[test]
    fn bytes_have_a_valid_header_checksum_and_padding() {
        let peak = Peak {
            pass: 300,
            magnitude: 0x1111,
            bin: 0x2222,
        };
        let sig = Signature {
            samples: 16_000,
            bands: [vec![], vec![peak], vec![], vec![]],
        };
        let b = sig.to_bytes();

        // 48-byte header + 8-byte first chunk + band chunk (8 + 10 bytes of peaks + 2 of padding).
        assert_eq!(b.len(), 48 + 8 + 8 + 12);
        assert_eq!(u32_at(&b, 0), 0xcafe_2580);
        assert_eq!(u32_at(&b, 4), crc32fast::hash(&b[8..]));
        assert_eq!(u32_at(&b, 8), 28);
        assert_eq!(u32_at(&b, 40), 16_000 + 3840);
        assert_eq!(u32_at(&b, 52), 28);
        assert_eq!(u32_at(&b, 56), 0x6003_0041);
        assert_eq!(u32_at(&b, 60), 10);
        // Pass 300 is too far for a 1-byte step: 0xff, the pass, then a step of 0.
        assert_eq!(
            b[64..],
            [0xff, 0x2c, 0x01, 0, 0, 0, 0x11, 0x11, 0x22, 0x22, 0, 0]
        );
    }
}
