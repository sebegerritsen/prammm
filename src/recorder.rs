//! One call on disk: `audio\<id>\part-NN.wav` plus `call.json`.
//!
//! A new part starts when the meeting app moves to another mic or output device, or when a capture
//! thread dies (device unplugged). Each part records its offset from the call start, so the
//! transcriber can put the parts back on one timeline.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Instant;

use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use log::{info, warn};
use serde::{Deserialize, Serialize};

use crate::capture::{self, RecordStats, Source};
use crate::sessions::Call;

pub const META_FILE: &str = "call.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CallStatus {
    /// Still being recorded (or the app stopped mid-call).
    Recording,
    /// Finished; waiting for transcription.
    Recorded,
    /// Being transcribed by `prammm process`.
    Transcribing,
    /// Transcribed but not filed (filing failed; `prammm refile` retries).
    Transcribed,
    /// Transcript written to its folder.
    Filed,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PartMeta {
    pub file: String,
    /// Seconds from the call start to the start of this part.
    pub offset_seconds: f64,
    pub mic: String,
    pub output: String,
    #[serde(default)]
    pub seconds: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallMeta {
    pub id: String,
    pub started: DateTime<Local>,
    #[serde(default)]
    pub ended: Option<DateTime<Local>>,
    pub status: CallStatus,
    pub parts: Vec<PartMeta>,
    #[serde(default)]
    pub error: Option<String>,
    /// Titles of Teams windows seen during the call; they pick the right event when two overlap.
    #[serde(default)]
    pub window_titles: Vec<String>,
    /// Where the transcript was filed.
    #[serde(default)]
    pub filing: Option<crate::organize::Filing>,
    /// Summary and suggested title from the local model.
    #[serde(default)]
    pub summary: Option<crate::summarize::Summary>,
    /// Why the last summary attempt failed.
    #[serde(default)]
    pub summary_error: Option<String>,
    /// A title typed in the UI. It names the file and picks the folder like a calendar title.
    #[serde(default)]
    pub title_override: Option<String>,
    /// A folder chosen in the UI: a client folder name, "internal", "inbox" or a full path.
    #[serde(default)]
    pub folder_override: Option<String>,
}

impl CallMeta {
    pub fn load(dir: &Path) -> Result<Self> {
        let text = fs::read_to_string(dir.join(META_FILE))?;
        Ok(serde_json::from_str(&text)?)
    }

    pub fn save(&self, dir: &Path) -> Result<()> {
        let tmp = dir.join("call.json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        fs::rename(&tmp, dir.join(META_FILE))?;
        Ok(())
    }

    /// The title to show: the filed title, a typed title, the model's suggestion, or the time.
    pub fn display_title(&self) -> String {
        self.known_title().unwrap_or_else(|| format!("Call at {}", self.started.format("%H:%M")))
    }

    /// The title from the calendar, the user or the summary, if there is one yet.
    pub fn known_title(&self) -> Option<String> {
        if let Some(f) = &self.filing
            && f.title_source != "none"
            && let Some(title) = f.title.as_deref().filter(|t| !t.trim().is_empty())
        {
            return Some(title.trim().to_string());
        }
        if let Some(title) = self.title_override.as_deref().filter(|t| !t.trim().is_empty()) {
            return Some(title.trim().to_string());
        }
        if let Some(s) = self.summary.as_ref().filter(|s| !s.title.is_empty()) {
            return Some(s.title.clone());
        }
        None
    }
}

struct Part {
    stop: Arc<AtomicBool>,
    handle: JoinHandle<Result<RecordStats>>,
    began: Instant,
    mic_id: Option<String>,
    output_id: Option<String>,
}

pub struct CallRecording {
    pub dir: PathBuf,
    meta: CallMeta,
    started: Instant,
    part: Option<Part>,
}

impl CallRecording {
    pub fn start(audio_dir: &Path, devices: &Call) -> Result<Self> {
        let now = Local::now();
        let id = now.format("%Y%m%d-%H%M%S").to_string();
        let dir = audio_dir.join(&id);
        fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
        let mut call = Self {
            dir,
            meta: CallMeta {
                id,
                started: now,
                ended: None,
                status: CallStatus::Recording,
                parts: Vec::new(),
                error: None,
                window_titles: Vec::new(),
                filing: None,
                summary: None,
                summary_error: None,
                title_override: None,
                folder_override: None,
            },
            started: Instant::now(),
            part: None,
        };
        call.start_part(devices)?;
        info!("call {} started", call.meta.id);
        Ok(call)
    }

    pub fn id(&self) -> &str {
        &self.meta.id
    }

    pub fn started(&self) -> DateTime<Local> {
        self.meta.started
    }

    /// Remembers the meeting app's window titles seen during the call (kept in call.json, never logged).
    pub fn note_window_titles(&mut self, titles: Vec<String>) {
        const MAX: usize = 30;
        let mut changed = false;
        for title in titles {
            if self.meta.window_titles.len() < MAX && !self.meta.window_titles.contains(&title) {
                self.meta.window_titles.push(title);
                changed = true;
            }
        }
        if changed && let Err(e) = self.meta.save(&self.dir) {
            warn!("call {}: cannot save call.json: {e:#}", self.meta.id);
        }
    }

    /// Follows the meeting app to another device, and replaces a capture that died.
    pub fn follow(&mut self, devices: &Call) -> Result<()> {
        let Some(part) = &self.part else {
            return self.start_part(devices);
        };
        let moved = |current: &Option<String>, now: &Option<String>| {
            now.is_some() && now != current
        };
        let reason = if part.handle.is_finished() {
            Some("capture stopped")
        } else if moved(&part.mic_id, &devices.mic_device_id) {
            Some("the call changed mic")
        } else if moved(&part.output_id, &devices.output_device_id) {
            Some("the call changed output")
        } else {
            None
        };
        if let Some(reason) = reason {
            info!("call {}: new part ({reason})", self.meta.id);
            let died_young = part.handle.is_finished() && part.began.elapsed().as_secs() < 5;
            // Keep the devices that the app didn't report this poll.
            let next = if died_young {
                // The device is probably gone: fall back to the system defaults.
                Call::default()
            } else {
                Call {
                    mic_device_id: devices.mic_device_id.clone().or(part.mic_id.clone()),
                    output_device_id: devices.output_device_id.clone().or(part.output_id.clone()),
                    app: devices.app,
                }
            };
            self.stop_part();
            self.start_part(&next)?;
        }
        Ok(())
    }

    /// Stops recording and marks the call ready for transcription.
    pub fn finish(mut self) -> Result<CallMeta> {
        self.stop_part();
        self.meta.ended = Some(Local::now());
        self.meta.status = CallStatus::Recorded;
        self.meta.save(&self.dir)?;
        info!(
            "call {} recorded: {:.0} s in {} part(s)",
            self.meta.id,
            self.started.elapsed().as_secs_f64(),
            self.meta.parts.len()
        );
        Ok(self.meta.clone())
    }

    /// Stops recording and deletes everything of this call.
    pub fn discard(mut self) -> Result<()> {
        self.stop_part();
        fs::remove_dir_all(&self.dir)
            .with_context(|| format!("cannot delete {}", self.dir.display()))?;
        info!("call {} discarded", self.meta.id);
        Ok(())
    }

    fn start_part(&mut self, devices: &Call) -> Result<()> {
        let mic = match &devices.mic_device_id {
            Some(id) => Source::DeviceId(id.clone()),
            None => Source::Mic,
        };
        let output = match &devices.output_device_id {
            Some(id) => Source::DeviceId(id.clone()),
            None => Source::SystemLoopback,
        };
        let number = self.meta.parts.len() + 1;
        let file = format!("part-{number:02}.wav");
        let path = self.dir.join(&file);
        let stop = Arc::new(AtomicBool::new(false));
        let handle = {
            let stop = stop.clone();
            std::thread::Builder::new()
                .name(format!("record-part-{number}"))
                .spawn(move || capture::record([mic, output], &path, stop, None))?
        };
        self.meta.parts.push(PartMeta {
            file,
            offset_seconds: self.started.elapsed().as_secs_f64(),
            mic: capture::device_name(devices.mic_device_id.as_deref(), "default mic"),
            output: capture::device_name(devices.output_device_id.as_deref(), if cfg!(target_os = "macos") { "all apps" } else { "default output" }),
            seconds: None,
        });
        self.part = Some(Part {
            stop,
            handle,
            began: Instant::now(),
            mic_id: devices.mic_device_id.clone(),
            output_id: devices.output_device_id.clone(),
        });
        self.meta.save(&self.dir)?;
        Ok(())
    }

    fn stop_part(&mut self) {
        let Some(part) = self.part.take() else {
            return;
        };
        part.stop.store(true, Ordering::Relaxed);
        let result = part
            .handle
            .join()
            .map_err(|_| anyhow::anyhow!("capture thread panicked"))
            .and_then(|r| r);
        let last = self.meta.parts.last_mut().expect("a part was started");
        match result {
            Ok(stats) => last.seconds = Some(stats.seconds),
            Err(e) => {
                warn!("call {}: {} failed: {e:#}", self.meta.id, last.file);
                self.meta.error = Some(format!("{}: {e:#}", last.file));
            }
        }
        if let Err(e) = self.meta.save(&self.dir) {
            warn!("call {}: cannot save {META_FILE}: {e:#}", self.meta.id);
        }
    }
}

impl Drop for CallRecording {
    fn drop(&mut self) {
        self.stop_part();
    }
}

/// Calls left in `Recording` or `Transcribing` by a crash or a forced quit go back to `Recorded`.
pub fn recover_interrupted(audio_dir: &Path) -> Vec<String> {
    let mut recovered = Vec::new();
    let Ok(entries) = fs::read_dir(audio_dir) else {
        return recovered;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        let Ok(mut meta) = CallMeta::load(&dir) else {
            continue;
        };
        let note = match meta.status {
            CallStatus::Recording => "recording was interrupted",
            CallStatus::Transcribing => "transcription was interrupted; will retry",
            _ => continue,
        };
        meta.status = CallStatus::Recorded;
        meta.error = Some(note.into());
        if meta.save(&dir).is_ok() {
            recovered.push(meta.id);
        }
    }
    recovered
}
