//! Version 1 of the audio frame. The negative-frequency bins mirror the positive
//! bins, so the emitted waveform is real-valued and needs just one audio channel.

use rustfft::{Fft, FftPlanner, num_complex::Complex32};
use std::sync::Arc;

pub const FRAME_BYTES: usize = 1044;
const FFT_LEN: usize = 512;
const PREFIX: usize = 64;
const SYMBOL: usize = FFT_LEN + PREFIX;
const CARRIERS: std::ops::Range<usize> = 16..176;
const TRAINING_SYMBOLS: usize = 3;
const DATA_SYMBOLS: usize = 29;
pub const FRAME_SAMPLES: usize = (TRAINING_SYMBOLS + DATA_SYMBOLS) * SYMBOL;
const SYNCHRONIZATION_STRIDE: usize = 4;

pub struct Modem {
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
    bins: Vec<Complex32>,
    scratch: Vec<Complex32>,
    sync: Vec<i16>,
    training: Vec<i16>,
    training_signs: [f32; 176],
}

fn pilot(bin: usize) -> bool {
    (bin - CARRIERS.start).is_multiple_of(10)
}

fn pilot_value(bin: usize, symbol: usize) -> Complex32 {
    let sign = if ((bin - CARRIERS.start) / 10 + symbol).is_multiple_of(2) {
        1.0
    } else {
        -1.0
    };
    Complex32::new(sign, sign)
}

impl Modem {
    pub fn new() -> Self {
        let mut planner = FftPlanner::new();
        let forward = planner.plan_fft_forward(FFT_LEN);
        let inverse = planner.plan_fft_inverse(FFT_LEN);
        let mut modem = Self {
            scratch: vec![
                Complex32::default();
                forward
                    .get_inplace_scratch_len()
                    .max(inverse.get_inplace_scratch_len())
            ],
            forward,
            inverse,
            bins: vec![Complex32::default(); FFT_LEN],
            sync: Vec::new(),
            training: Vec::new(),
            training_signs: [0.0; 176],
        };
        modem.sync = modem.training_symbol(0x917e_2c63, true);
        modem.training = modem.training_symbol(0xe637_a59b, false);
        modem
    }

    fn training_symbol(&mut self, mut state: u32, repeat_halves: bool) -> Vec<i16> {
        self.bins.fill(Complex32::default());
        for bin in CARRIERS {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let sign = if state & 1 == 0 { 1.0 } else { -1.0 };
            if !repeat_halves || bin.is_multiple_of(2) {
                self.set_bin(bin, Complex32::new(sign, 0.0));
            }
            if !repeat_halves {
                self.training_signs[bin] = sign;
            }
        }
        let mut samples = Vec::with_capacity(SYMBOL);
        self.append_symbol(&mut samples);
        samples
    }

    fn set_bin(&mut self, bin: usize, value: Complex32) {
        self.bins[bin] = value;
        self.bins[FFT_LEN - bin] = value.conj();
    }

    fn append_symbol(&mut self, samples: &mut Vec<i16>) {
        self.inverse
            .process_with_scratch(&mut self.bins, &mut self.scratch);
        let peak = self
            .bins
            .iter()
            .map(|sample| sample.re.abs())
            .fold(0.0, f32::max);
        let gain = (26_000.0 / peak).min(350.0);
        for sample in self.bins[FFT_LEN - PREFIX..].iter().chain(&self.bins) {
            samples.push((sample.re * gain).round() as i16);
        }
    }

    #[cfg(test)]
    pub fn encode(&mut self, frame: &[u8; FRAME_BYTES], samples: &mut Vec<i16>) {
        samples.clear();
        samples.extend_from_slice(&self.sync);
        samples.extend_from_slice(&self.sync);
        samples.extend_from_slice(&self.training);
        let mut bits = 0;
        for symbol in 0..DATA_SYMBOLS {
            self.bins.fill(Complex32::default());
            for bin in CARRIERS {
                let value = if pilot(bin) {
                    pilot_value(bin, symbol)
                } else {
                    let bits_in_carrier = (frame[bits / 8] >> (bits % 8)) & 3;
                    bits += 2;
                    Complex32::new(
                        if bits_in_carrier & 1 == 0 { 1.0 } else { -1.0 },
                        if bits_in_carrier & 2 == 0 { 1.0 } else { -1.0 },
                    )
                };
                self.set_bin(bin, value);
            }
            self.append_symbol(samples);
        }
        debug_assert_eq!(bits, FRAME_BYTES * 8);
    }

    pub fn find_frame(&self, samples: &[f32], center: usize, radius: usize) -> Option<usize> {
        let last = samples.len().checked_sub(FRAME_SAMPLES)?;
        let first = center.saturating_sub(radius);
        let last = last.min(center.saturating_add(radius));
        let sync = &self.sync[PREFIX..];
        let training = &self.training[PREFIX..];
        let sync_energy = template_energy(sync);
        let training_energy = template_energy(training);
        let mut best = None;
        let mut best_score = 0.42;
        for sample in first..=last {
            let score0 = correlate(
                &samples[sample + PREFIX..sample + SYMBOL],
                sync,
                sync_energy,
            );
            if score0.abs() <= best_score {
                continue;
            }
            let score1 = correlate(
                &samples[sample + PREFIX + SYMBOL..sample + 2 * SYMBOL],
                sync,
                sync_energy,
            );
            if score1.abs() <= best_score || score0.signum() != score1.signum() {
                continue;
            }
            // Both repeats and the distinct training symbol must line up. Otherwise
            // one intact repeat after an erasure can look like an earlier frame.
            let score2 = correlate(
                &samples[sample + PREFIX + 2 * SYMBOL..sample + 3 * SYMBOL],
                training,
                training_energy,
            );
            if score2.signum() != score0.signum() {
                continue;
            }
            let score = score0.abs().min(score1.abs()).min(score2.abs());
            if score > best_score {
                best_score = score;
                best = Some(sample);
            }
        }
        best
    }

    fn transform(&mut self, frame: &[f32], symbol: usize) {
        let offset = symbol * SYMBOL + PREFIX;
        for (bin, &sample) in self.bins.iter_mut().zip(&frame[offset..offset + FFT_LEN]) {
            *bin = Complex32::new(sample, 0.0);
        }
        self.forward
            .process_with_scratch(&mut self.bins, &mut self.scratch);
    }

    pub fn decode(&mut self, frame: &[f32]) -> [u8; FRAME_BYTES] {
        self.transform(frame, TRAINING_SYMBOLS - 1);
        let mut channel = [Complex32::default(); 176];
        for bin in CARRIERS {
            channel[bin] = self.bins[bin].conj() * self.training_signs[bin];
        }

        let mut bytes = [0; FRAME_BYTES];
        let mut bits = 0;
        for symbol in 0..DATA_SYMBOLS {
            self.transform(frame, TRAINING_SYMBOLS + symbol);
            let (phase, slope) = self.pilot_phase(&channel, symbol);
            // The pilot phase slope measures fractional sample offset across the symbol.
            let mut correction = Complex32::from_polar(1.0, -phase - slope * CARRIERS.start as f32);
            let step = Complex32::from_polar(1.0, -slope);
            for bin in CARRIERS {
                if !pilot(bin) {
                    let value = self.bins[bin] * channel[bin] * correction;
                    let pair = u8::from(value.re < 0.0) | (u8::from(value.im < 0.0) << 1);
                    bytes[bits / 8] |= pair << (bits % 8);
                    bits += 2;
                }
                correction *= step;
            }
        }
        bytes
    }

    fn pilot_phase(&self, channel: &[Complex32; 176], symbol: usize) -> (f32, f32) {
        // A weighted line fit lets strong pilots dominate bins attenuated by the input.
        let mut previous: Option<f32> = None;
        let mut weight_sum = 0.0;
        let (mut x, mut y, mut xx, mut xy) = (0.0, 0.0, 0.0, 0.0);
        let peak = CARRIERS
            .filter(|&bin| pilot(bin))
            .map(|bin| channel[bin].norm())
            .fold(0.0, f32::max);
        for bin in CARRIERS.step_by(10) {
            if channel[bin].norm() < peak * 0.12 {
                continue;
            }
            let value = self.bins[bin] * channel[bin] * pilot_value(bin, symbol).conj();
            let weight = value.norm();
            if weight == 0.0 {
                continue;
            }
            let mut angle = value.arg();
            if let Some(previous) = previous {
                angle +=
                    ((previous - angle) / std::f32::consts::TAU).round() * std::f32::consts::TAU;
            }
            previous = Some(angle);
            let bin = bin as f32;
            weight_sum += weight;
            x += weight * bin;
            y += weight * angle;
            xx += weight * bin * bin;
            xy += weight * bin * angle;
        }
        if weight_sum == 0.0 {
            return (0.0, 0.0);
        }
        let denominator = weight_sum * xx - x * x;
        let slope = if denominator > 0.0 {
            (weight_sum * xy - x * y) / denominator
        } else {
            0.0
        };
        ((y - slope * x) / weight_sum, slope)
    }
}

fn template_energy(template: &[i16]) -> f32 {
    template
        .iter()
        .step_by(SYNCHRONIZATION_STRIDE)
        .map(|&sample| (sample as f32).powi(2))
        .sum()
}

fn correlate(samples: &[f32], template: &[i16], energy: f32) -> f32 {
    let mut dot = 0.0;
    let mut signal_energy = 0.0;
    for index in (0..FFT_LEN).step_by(SYNCHRONIZATION_STRIDE) {
        let sample = samples[index];
        dot += sample * template[index] as f32;
        signal_energy += sample * sample;
    }
    if signal_energy > 1.0e4 {
        dot / (energy * signal_energy).sqrt()
    } else {
        0.0
    }
}
