//! Converts a stream of samples to another rate (48 or 44.1 kHz to 16 kHz). WASAPI does this
//! itself; Core Audio hands over the device's own rate, so macOS uses this.
//!
//! Windowed-sinc interpolation: each output sample is a weighted sum of the input around its
//! position, with a low-pass below the new Nyquist frequency, so speech stays clean.

use std::f64::consts::PI;

pub struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// Low-pass cutoff as a fraction of the input's Nyquist frequency.
    cutoff: f64,
    /// Input samples used on each side of an output position.
    half: f64,
    /// Input not yet fully used.
    buffer: Vec<f32>,
    /// Position of the next output sample in `buffer`.
    position: f64,
}

/// Zero crossings of the sinc on each side: more is sharper, and slower.
const ZERO_CROSSINGS: f64 = 8.0;

impl Resampler {
    pub fn new(input_rate: f64, output_rate: f64) -> Self {
        let step = input_rate / output_rate;
        let cutoff = 0.9 * (output_rate / input_rate).min(1.0);
        Self {
            step,
            cutoff,
            half: (ZERO_CROSSINGS / cutoff).ceil(),
            buffer: Vec::new(),
            position: 0.0,
        }
    }

    /// Resamples the next piece of the stream. Output lags the input by `half` input samples.
    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        self.buffer.extend_from_slice(input);
        let mut out = Vec::with_capacity((input.len() as f64 / self.step) as usize + 2);
        let last = self.buffer.len() as f64 - 1.0;
        while self.position + self.half <= last {
            out.push(self.sample_at(self.position));
            self.position += self.step;
        }
        // Keep only what the next outputs still need.
        let used = ((self.position - self.half).floor().max(0.0) as usize).min(self.buffer.len());
        self.buffer.drain(..used);
        self.position -= used as f64;
        out
    }

    fn sample_at(&self, center: f64) -> f32 {
        let first = (center - self.half).ceil().max(0.0) as usize;
        let last = ((center + self.half).floor() as usize).min(self.buffer.len() - 1);
        let mut sum = 0.0;
        let mut weights = 0.0;
        for (i, &x) in self.buffer.iter().enumerate().take(last + 1).skip(first) {
            let distance = i as f64 - center;
            let weight = self.kernel(distance);
            sum += x as f64 * weight;
            weights += weight;
        }
        if weights.abs() < 1e-9 { 0.0 } else { (sum / weights) as f32 }
    }

    /// Low-pass sinc with a Hann window.
    fn kernel(&self, distance: f64) -> f64 {
        if distance.abs() >= self.half {
            return 0.0;
        }
        let x = distance * self.cutoff;
        let sinc = if x.abs() < 1e-9 { 1.0 } else { (PI * x).sin() / (PI * x) };
        let window = 0.5 + 0.5 * (PI * distance / self.half).cos();
        sinc * window
    }
}

/// Averages interleaved channels into one.
pub fn downmix(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    interleaved
        .chunks_exact(channels)
        .map(|frame| frame.iter().sum::<f32>() / channels as f32)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: f64, freq: f64, seconds: f64) -> Vec<f32> {
        (0..(rate * seconds) as usize)
            .map(|i| (2.0 * PI * freq * i as f64 / rate).sin() as f32 * 0.5)
            .collect()
    }

    fn rms(samples: &[f32]) -> f64 {
        (samples.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / samples.len() as f64).sqrt()
    }

    /// Runs the input through in pieces of `chunk`, as a device would deliver it.
    fn run(r: &mut Resampler, input: &[f32], chunk: usize) -> Vec<f32> {
        input.chunks(chunk).flat_map(|c| r.process(c)).collect()
    }

    #[test]
    fn keeps_the_length_and_speech_band() {
        for rate in [48_000.0, 44_100.0] {
            let mut r = Resampler::new(rate, 16_000.0);
            let out = run(&mut r, &tone(rate, 1000.0, 2.0), 512);
            // Two seconds in, two seconds out, less the filter's delay.
            assert!((out.len() as i64 - 32_000).abs() < 100, "{rate}: {} samples", out.len());
            // A 1 kHz tone keeps its level (0.5 peak = 0.354 RMS).
            let level = rms(&out[1000..out.len() - 1000]);
            assert!((level - 0.354).abs() < 0.01, "{rate}: rms {level}");
        }
    }

    #[test]
    fn removes_what_16_khz_cannot_hold() {
        // 12 kHz is above the new Nyquist (8 kHz); it must not fold back as a 4 kHz tone.
        let mut r = Resampler::new(48_000.0, 16_000.0);
        let out = run(&mut r, &tone(48_000.0, 12_000.0, 1.0), 480);
        assert!(rms(&out[500..]) < 0.01, "rms {}", rms(&out[500..]));
    }

    #[test]
    fn chunk_size_does_not_matter() {
        let input = tone(48_000.0, 440.0, 0.5);
        let a = run(&mut Resampler::new(48_000.0, 16_000.0), &input, 128);
        let b = run(&mut Resampler::new(48_000.0, 16_000.0), &input, 4096);
        assert_eq!(a.len(), b.len());
        assert!(a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 1e-6));
    }

    #[test]
    fn same_rate_passes_through() {
        let input = tone(16_000.0, 300.0, 0.25);
        let out = run(&mut Resampler::new(16_000.0, 16_000.0), &input, 100);
        let delay = input.len() - out.len();
        assert!(delay < 20);
        assert!(out.iter().zip(&input).all(|(o, i)| (o - i).abs() < 0.01));
    }

    #[test]
    fn downmix_averages() {
        assert_eq!(downmix(&[1.0, 0.0, 0.5, 0.5], 2), vec![0.5, 0.5]);
        assert_eq!(downmix(&[0.25], 1), vec![0.25]);
    }
}
