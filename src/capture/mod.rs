//! Records two sources into one 2-channel 16 kHz WAV: left = my mic, right = the others.
//!
//! Both sources run in their own thread and send packets with their timestamp (WASAPI's QPC
//! on Windows, Core Audio's host time on macOS, both in 100 ns units). The writer places each
//! packet by timestamp, so a source that delivers nothing while silent (loopback does that)
//! is padded with zeros and both channels stay in sync.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as backend;
pub mod resample;
#[cfg(windows)]
mod win;
#[cfg(windows)]
use win as backend;

pub use backend::device_name;

pub const SAMPLE_RATE: u32 = 16_000;
/// Packet timestamps are in 100 ns units (WASAPI's QPC; Core Audio host time is converted).
const TICKS_PER_SECOND: u64 = 10_000_000;
/// Gaps or overlaps below this many samples (20 ms) are ignored.
const SLACK: u64 = 320;
/// A source that sent nothing for this long is padded with silence up to the other one.
const IDLE_PAD_AFTER: Duration = Duration::from_millis(1000);

#[derive(Debug, Clone)]
pub enum Source {
    /// Default communications microphone (on macOS: the default input device).
    Mic,
    /// The capture device whose name contains this text.
    MicNamed(String),
    /// Everything played on the default output device (on macOS: by every app but Prammm).
    SystemLoopback,
    /// Everything played on the output device whose name contains this text (Windows only).
    DeviceLoopback(String),
    /// A device by its endpoint id: a mic records, an output device records its loopback.
    DeviceId(String),
    /// Only what this process plays; `tree` adds its child processes.
    ProcessLoopback { pid: u32, tree: bool },
}

pub(crate) struct Packet {
    pub(crate) channel: usize,
    pub(crate) timestamp: Option<u64>,
    pub(crate) samples: Vec<f32>,
}

#[derive(Debug, Default)]
pub struct RecordStats {
    pub seconds: f64,
    pub packets: [u64; 2],
    pub padded_samples: [u64; 2],
    pub trimmed_samples: [u64; 2],
}

/// Records `sources[0]` to the left channel and `sources[1]` to the right channel
/// until `stop` is set or `max` has passed.
pub fn record(
    sources: [Source; 2],
    out: &Path,
    stop: Arc<AtomicBool>,
    max: Option<Duration>,
) -> Result<RecordStats> {
    let (tx, rx) = mpsc::channel::<Packet>();
    // The mic's echo canceller needs the output device as its reference.
    let reference = backend::aec_reference(&sources[1]);
    let mut handles = Vec::new();
    for (channel, source) in sources.into_iter().enumerate() {
        let tx = tx.clone();
        let stop = stop.clone();
        let reference = reference.clone();
        handles.push(
            thread::Builder::new()
                .name(format!("capture-{channel}"))
                .spawn(move || backend::capture_loop(source, channel, reference, tx, stop))?,
        );
    }
    drop(tx);

    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(out, spec)
        .with_context(|| format!("cannot create {}", out.display()))?;

    let started = Instant::now();
    let mut stats = RecordStats::default();
    let mut tracks = [Track::default(), Track::default()];
    let mut origin: Option<u64> = None;
    let mut last_flush = Instant::now();

    loop {
        if max.is_some_and(|m| started.elapsed() >= m) {
            stop.store(true, Ordering::Relaxed);
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(packet) => {
                let ch = packet.channel;
                stats.packets[ch] += 1;
                if let Some(ts) = packet.timestamp {
                    origin.get_or_insert(ts);
                }
                tracks[ch].place(packet, origin, &mut stats, ch);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        // A source that went quiet (loopback while nobody talks) catches up with silence.
        let lead = tracks[0].placed.max(tracks[1].placed);
        for (ch, track) in tracks.iter_mut().enumerate() {
            if track.last_packet.elapsed() >= IDLE_PAD_AFTER && track.placed < lead {
                stats.padded_samples[ch] += lead - track.placed;
                track.pad(lead - track.placed);
            }
        }

        write_interleaved(&mut writer, &mut tracks, false)?;
        if last_flush.elapsed() >= Duration::from_secs(5) {
            // hound rewrites the header on flush, so a crash still leaves a valid file.
            writer.flush()?;
            last_flush = Instant::now();
        }
    }

    for handle in handles {
        match handle.join() {
            Ok(result) => result?,
            Err(_) => anyhow::bail!("a capture thread panicked"),
        }
    }
    write_interleaved(&mut writer, &mut tracks, true)?;
    writer.finalize()?;
    stats.seconds = tracks[0].placed.max(tracks[1].placed) as f64 / SAMPLE_RATE as f64;
    Ok(stats)
}

struct Track {
    pending: VecDeque<f32>,
    /// Samples placed on the timeline so far, written or pending.
    placed: u64,
    last_packet: Instant,
}

impl Default for Track {
    fn default() -> Self {
        Self {
            pending: VecDeque::new(),
            placed: 0,
            last_packet: Instant::now(),
        }
    }
}

impl Track {
    fn pad(&mut self, n: u64) {
        self.pending.extend(std::iter::repeat_n(0.0, n as usize));
        self.placed += n;
    }

    fn place(&mut self, packet: Packet, origin: Option<u64>, stats: &mut RecordStats, ch: usize) {
        self.last_packet = Instant::now();
        let mut samples = packet.samples.as_slice();
        if let (Some(ts), Some(origin)) = (packet.timestamp, origin) {
            if ts < origin {
                let skip = ((origin - ts) * SAMPLE_RATE as u64 / TICKS_PER_SECOND) as usize;
                stats.trimmed_samples[ch] += skip.min(samples.len()) as u64;
                samples = &samples[skip.min(samples.len())..];
                if samples.is_empty() {
                    return;
                }
            } else {
                let position = (ts - origin) * SAMPLE_RATE as u64 / TICKS_PER_SECOND;
                if position > self.placed + SLACK {
                    stats.padded_samples[ch] += position - self.placed;
                    self.pad(position - self.placed);
                } else if position + SLACK < self.placed {
                    let overlap = ((self.placed - position) as usize).min(samples.len());
                    stats.trimmed_samples[ch] += overlap as u64;
                    samples = &samples[overlap..];
                }
            }
        }
        self.pending.extend(samples.iter().copied());
        self.placed += samples.len() as u64;
    }
}

fn write_interleaved<W: std::io::Write + std::io::Seek>(
    writer: &mut hound::WavWriter<W>,
    tracks: &mut [Track; 2],
    final_flush: bool,
) -> Result<()> {
    if final_flush {
        let longest = tracks[0].pending.len().max(tracks[1].pending.len());
        for track in tracks.iter_mut() {
            let missing = longest - track.pending.len();
            track.pending.extend(std::iter::repeat_n(0.0, missing));
        }
    }
    let frames = tracks[0].pending.len().min(tracks[1].pending.len());
    for _ in 0..frames {
        for track in tracks.iter_mut() {
            let sample = track.pending.pop_front().unwrap_or(0.0);
            writer.write_sample((sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)?;
        }
    }
    Ok(())
}

