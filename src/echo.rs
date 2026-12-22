//! Echo cancelling for the mic channel, after the call: what the others said comes out of
//! the speakers, back into the mic, and would show up a second time under "Me".
//!
//! The right channel holds exactly what was played, so it is the reference for WebRTC's echo
//! canceller (AEC3, the one browsers use for calls; a pure Rust port). Windows needs none of
//! this: there the mic's own echo canceller runs while recording.

use sonora::config::EchoCanceller;
use sonora::{AudioProcessing, Config, StreamConfig};

use crate::capture::SAMPLE_RATE;

/// Whether the mic channel still has the echo in it when the call is transcribed.
pub const NEEDED: bool = cfg!(target_os = "macos");

/// AEC3 works on 10 ms frames.
const FRAME: usize = SAMPLE_RATE as usize / 100;

/// The mic channel without the echo of `played` (same length and rate as `mic`).
pub fn cancel(mic: &[f32], played: &[f32]) -> Vec<f32> {
    let stream = StreamConfig::new(SAMPLE_RATE, 1);
    let mut apm = AudioProcessing::builder()
        .config(Config {
            echo_canceller: Some(EchoCanceller::default()),
            ..Default::default()
        })
        .capture_config(stream)
        .render_config(stream)
        .build();
    let mut out = Vec::with_capacity(mic.len());
    let mut render_out = vec![0.0f32; FRAME];
    let mut capture = vec![0.0f32; FRAME];
    let mut reference = vec![0.0f32; FRAME];
    let mut cleaned = vec![0.0f32; FRAME];
    for start in (0..mic.len()).step_by(FRAME) {
        let end = (start + FRAME).min(mic.len());
        let n = end - start;
        capture.fill(0.0);
        capture[..n].copy_from_slice(&mic[start..end]);
        reference.fill(0.0);
        if start < played.len() {
            let r_end = end.min(played.len());
            reference[..r_end - start].copy_from_slice(&played[start..r_end]);
        }
        // What was played first, then what the mic heard in the same 10 ms.
        let render_ok = apm.process_render_f32(&[&reference], &mut [&mut render_out]).is_ok();
        let capture_ok = render_ok && apm.process_capture_f32(&[&capture], &mut [&mut cleaned]).is_ok();
        out.extend_from_slice(if capture_ok { &cleaned[..n] } else { &capture[..n] });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Speech-like noise in 3 s turns; `talks` says which seconds the speaker talks.
    fn voice(seconds: usize, mut seed: u64, talks: impl Fn(usize) -> bool) -> Vec<f32> {
        let mut smooth = 0.0f32;
        (0..seconds * 16_000)
            .map(|i| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let white = (seed >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0;
                smooth = 0.7 * smooth + 0.3 * white;
                let t = i as f32 / 16_000.0;
                let syllables = 0.5 + 0.5 * (t * 2.0 * std::f32::consts::PI * 3.0).sin();
                if talks(i / 16_000) { smooth * syllables * 0.4 } else { 0.0 }
            })
            .collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }

    #[test]
    fn removes_the_echo_and_keeps_my_voice() {
        let others = voice(24, 1, |s| (s / 3) % 2 == 0);
        let me = voice(24, 99, |s| (s / 3) % 2 == 1 && s >= 12);
        // Speakers to mic: 120 ms late, half as loud, a little smeared.
        let delay = 16_000 * 120 / 1000;
        let mic: Vec<f32> = (0..others.len())
            .map(|i| {
                let echo = if i > delay + 5 { 0.5 * others[i - delay] + 0.2 * others[i - delay - 5] } else { 0.0 };
                echo + me[i]
            })
            .collect();
        let cleaned = cancel(&mic, &others);
        assert_eq!(cleaned.len(), mic.len());
        // While only the others talk (after the canceller has settled), the mic goes quiet.
        for second in [6, 12, 18] {
            let range = second * 16_000..(second + 2) * 16_000;
            let (before, after) = (rms(&mic[range.clone()]), rms(&cleaned[range]));
            assert!(after < before / 10.0, "{second} s: {before} -> {after}");
        }
        // While I talk alone, I stay (within 2 dB).
        for second in [15, 21] {
            let range = second * 16_000..(second + 2) * 16_000;
            let (mine, after) = (rms(&me[range.clone()]), rms(&cleaned[range]));
            assert!(after > mine * 0.8 && after < mine * 1.25, "{second} s: {mine} -> {after}");
        }
    }

    #[test]
    fn shorter_reference_is_fine() {
        let mic = vec![0.1f32; 16_005];
        assert_eq!(cancel(&mic, &[0.0; 100]).len(), 16_005);
    }
}
