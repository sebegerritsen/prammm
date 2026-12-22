//! Speech to text: Silero VAD cuts each channel into speech segments, Parakeet transcribes them.

use std::path::Path;

use anyhow::{Context, Result, bail};
use sherpa_onnx::{
    OfflineRecognizer, OfflineRecognizerConfig, SileroVadModelConfig, VadModelConfig,
    VoiceActivityDetector,
};

use crate::capture::SAMPLE_RATE;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Speaker {
    Me,
    Others,
}

impl Speaker {
    pub fn label(self) -> &'static str {
        match self {
            Speaker::Me => "Me",
            Speaker::Others => "Others",
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Turn {
    pub speaker: Speaker,
    pub start: f64,
    pub end: f64,
    pub text: String,
}

pub struct Engine {
    recognizer: OfflineRecognizer,
    vad_config: VadModelConfig,
}

/// The start of the error when a model file is missing (the download hasn't finished).
pub const MODEL_MISSING: &str = "model file missing";

/// The files transcription needs.
fn model_files(models: &Path) -> [std::path::PathBuf; 5] {
    let parakeet = models.join("parakeet-tdt-0.6b-v3");
    [
        parakeet.join("encoder.int8.onnx"),
        parakeet.join("decoder.int8.onnx"),
        parakeet.join("joiner.int8.onnx"),
        parakeet.join("tokens.txt"),
        models.join("silero-vad").join("silero_vad.onnx"),
    ]
}

/// All speech model files are there, so a call can be transcribed.
pub fn models_ready(models: &Path) -> bool {
    model_files(models).iter().all(|f| f.is_file())
}

impl Engine {
    pub fn new(models: &Path, threads: i32) -> Result<Self> {
        let parakeet = models.join("parakeet-tdt-0.6b-v3");
        let vad_model = models.join("silero-vad").join("silero_vad.onnx");
        for file in model_files(models) {
            if !file.is_file() {
                bail!("{MODEL_MISSING}: {}", file.display());
            }
        }
        let path = |p: std::path::PathBuf| Some(p.to_string_lossy().into_owned());

        let mut config = OfflineRecognizerConfig::default();
        config.model_config.transducer.encoder = path(parakeet.join("encoder.int8.onnx"));
        config.model_config.transducer.decoder = path(parakeet.join("decoder.int8.onnx"));
        config.model_config.transducer.joiner = path(parakeet.join("joiner.int8.onnx"));
        config.model_config.tokens = path(parakeet.join("tokens.txt"));
        config.model_config.model_type = Some("nemo_transducer".into());
        config.model_config.num_threads = threads;
        config.model_config.provider = Some("cpu".into());
        config.decoding_method = Some("greedy_search".into());
        let recognizer =
            OfflineRecognizer::create(&config).context("cannot load the Parakeet model")?;

        let vad_config = VadModelConfig {
            silero_vad: SileroVadModelConfig {
                model: path(vad_model),
                threshold: 0.5,
                min_silence_duration: 0.5,
                min_speech_duration: 0.25,
                window_size: 512,
                max_speech_duration: 20.0,
            },
            sample_rate: SAMPLE_RATE as i32,
            num_threads: 1,
            provider: Some("cpu".into()),
            ..Default::default()
        };
        Ok(Self {
            recognizer,
            vad_config,
        })
    }

    /// Transcribes one mono 16 kHz channel into turns with times in seconds.
    pub fn transcribe(&self, samples: &[f32], speaker: Speaker) -> Result<Vec<Turn>> {
        let vad = VoiceActivityDetector::create(&self.vad_config, 60.0)
            .context("cannot create the VAD")?;
        let mut turns = Vec::new();
        let window = self.vad_config.silero_vad.window_size as usize;
        for chunk in samples.chunks(window) {
            vad.accept_waveform(chunk);
            self.drain(&vad, speaker, &mut turns);
        }
        vad.flush();
        self.drain(&vad, speaker, &mut turns);
        Ok(turns)
    }

    fn drain(&self, vad: &VoiceActivityDetector, speaker: Speaker, turns: &mut Vec<Turn>) {
        while !vad.is_empty() {
            if let Some(segment) = vad.front() {
                let start = segment.start() as f64 / SAMPLE_RATE as f64;
                let end = start + segment.n() as f64 / SAMPLE_RATE as f64;
                let stream = self.recognizer.create_stream();
                stream.accept_waveform(SAMPLE_RATE as i32, segment.samples());
                self.recognizer.decode(&stream);
                if let Some(result) = stream.get_result() {
                    let text = result.text.trim();
                    if !text.is_empty() {
                        turns.push(Turn {
                            speaker,
                            start,
                            end,
                            text: text.to_string(),
                        });
                    }
                }
            }
            vad.pop();
        }
    }
}

/// Reads a 16 kHz WAV into one sample vector per channel.
pub fn read_wav(path: &Path) -> Result<Vec<Vec<f32>>> {
    let mut reader =
        hound::WavReader::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let spec = reader.spec();
    if spec.sample_rate != SAMPLE_RATE {
        bail!(
            "{} is {} Hz; convert it to 16 kHz first (ffmpeg -i in -ar 16000 out.wav)",
            path.display(),
            spec.sample_rate
        );
    }
    let interleaved: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<_, _>>()?,
        hound::SampleFormat::Int => {
            let scale = (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 / scale))
                .collect::<Result<_, _>>()?
        }
    };
    let channels = spec.channels as usize;
    let mut out = vec![Vec::with_capacity(interleaved.len() / channels); channels];
    for frame in interleaved.chunks_exact(channels) {
        for (ch, sample) in frame.iter().enumerate() {
            out[ch].push(*sample);
        }
    }
    Ok(out)
}

/// Both channels' turns in time order.
pub fn merge(mut turns: Vec<Turn>) -> Vec<Turn> {
    turns.sort_by(|a, b| a.start.total_cmp(&b.start));
    turns
}

pub fn format_time(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    format!("{:02}:{:02}:{:02}", total / 3600, (total / 60) % 60, total % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(speaker: Speaker, start: f64) -> Turn {
        Turn {
            speaker,
            start,
            end: start + 1.0,
            text: format!("{start}"),
        }
    }

    #[test]
    fn merge_orders_by_start() {
        let merged = merge(vec![
            turn(Speaker::Others, 5.0),
            turn(Speaker::Me, 1.0),
            turn(Speaker::Others, 3.0),
        ]);
        let starts: Vec<f64> = merged.iter().map(|t| t.start).collect();
        assert_eq!(starts, vec![1.0, 3.0, 5.0]);
    }

    #[test]
    fn time_format() {
        assert_eq!(format_time(0.0), "00:00:00");
        assert_eq!(format_time(3725.9), "01:02:05");
    }
}
