//! The background loop: polls which meeting app holds a mic, drives the detector and the
//! recorder, and takes commands from the tray (Record now, Stop, Pause).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, Local};
use log::{error, info, warn};

use crate::tr;
use crate::config::Config;
use crate::detector::{Detector, Event};
use crate::platform::{self, Background};
use crate::{paths, windows_titles};
use crate::recorder::{self, CallMeta, CallRecording, CallStatus};
use crate::sessions::{self, Call, ProcessTable};

pub const POLL_INTERVAL: Duration = Duration::from_secs(2);
pub const CONFIRM_AFTER: Duration = Duration::from_secs(10);
pub const END_AFTER: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Stop (and keep) any recording, and don't start new ones.
    Pause,
    Resume,
    /// Stop and keep the current recording; ignore this call from here on.
    StopCurrent,
    /// Stop and delete the current recording; ignore this call from here on.
    DiscardCurrent,
    /// Record the mic and all audio now, whatever app is in use, until stopped.
    RecordNow,
    /// Quit to install an update, but only when nothing is going on: no call, no recording, no
    /// transcription. Otherwise this does nothing.
    QuitForUpdate,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Idle,
    Paused,
    /// `what`: the app ("Zoom"), or "" for Record now.
    Recording { since: DateTime<Local>, what: String },
    Transcribing,
    Summarizing,
}

/// The toast after a call is processed.
fn done_message(meta: &CallMeta) -> String {
    match (&meta.status, &meta.filing) {
        (CallStatus::Filed, Some(filing)) => {
            let place = match filing.project.as_str() {
                "inbox" => tr!("the meetings inbox", "de inbox"),
                "internal" => tr!("Internal", "Intern"),
                client => client.to_string(),
            };
            match filing.title.as_deref().filter(|_| filing.title_source != "none") {
                Some(title) => tr!("Transcript ready: {title} (in {place})", "Transcript klaar: {title} (in {place})"),
                None => tr!("Transcript ready in {place}", "Transcript klaar in {place}"),
            }
        }
        (CallStatus::Transcribed, _) => {
            tr!(
                "Transcript ready, but it could not be filed (see the log)",
                "Transcript klaar, maar opslaan in de map is mislukt (zie het logboek)"
            )
        }
        _ => tr!(
            "Could not transcribe the last call (see the log)",
            "Het laatste gesprek kon niet worden uitgeschreven (zie het logboek)"
        ),
    }
}

/// Deletes the audio of filed calls older than `retention_days`. Transcripts and call.json stay.
pub fn delete_old_audio(audio_dir: &Path, retention_days: u32) -> usize {
    if retention_days == 0 {
        return 0;
    }
    let cutoff = Local::now() - chrono::Duration::days(retention_days.into());
    let mut deleted = 0;
    let Ok(entries) = std::fs::read_dir(audio_dir) else {
        return 0;
    };
    for dir in entries.flatten().map(|e| e.path()) {
        let Ok(meta) = CallMeta::load(&dir) else {
            continue;
        };
        if meta.status != CallStatus::Filed || meta.started > cutoff {
            continue;
        }
        for part in &meta.parts {
            let file = dir.join(&part.file);
            if file.is_file() && std::fs::remove_file(&file).is_ok() {
                deleted += 1;
            }
        }
    }
    deleted
}

/// Runs `prammm process <call>` for recorded calls, one at a time, in a low-priority process.
struct Worker {
    exe: PathBuf,
    job: Option<(PathBuf, Child, &'static str)>,
    last_scan: Option<Instant>,
    missing_exe_logged: bool,
    waiting_logged: bool,
    /// When a refile or summarize job last ran for a call.
    tried: HashMap<(PathBuf, &'static str), Instant>,
}

impl Worker {
    const SCAN_EVERY: Duration = Duration::from_secs(30);

    fn new() -> Self {
        Self {
            exe: platform::sibling_exe("prammm"),
            job: None,
            last_scan: None,
            missing_exe_logged: false,
            waiting_logged: false,
            tried: HashMap::new(),
        }
    }

    /// Stops the running job, for Quit. A transcription that was cut off is done again at
    /// the next start; a summary is tried again later.
    fn stop(&mut self) {
        if let Some((dir, mut child, verb)) = self.job.take() {
            info!("stopping {verb} of {}", dir.display());
            let _ = child.kill();
            let _ = child.wait();
            crate::llm::stop_server_left_running();
        }
    }

    /// The job running now: "process", "refile" or "summarize".
    fn current(&self) -> Option<&'static str> {
        self.job.as_ref().map(|(_, _, verb)| *verb)
    }

    /// Reaps a finished job, and starts the next one when `allowed` (no call being recorded).
    fn tick(&mut self, audio_dir: &Path, allowed: bool, scan_now: bool, notify: &Notify) {
        if let Some((dir, child, verb)) = &mut self.job {
            match child.try_wait() {
                Ok(None) => return,
                Ok(Some(exit)) => {
                    // A crash can't update call.json itself; mark it here.
                    if let Ok(mut meta) = CallMeta::load(dir) {
                        if meta.status == CallStatus::Transcribing {
                            meta.status = CallStatus::Failed;
                            meta.error = Some(format!("transcriber stopped ({exit})"));
                            let _ = meta.save(dir);
                        }
                        info!("call {}: transcriber done ({exit}), status {:?}", meta.id, meta.status);
                        if *verb == "process" {
                            notify(&done_message(&meta));
                            // It just tried the calendar and the summary; retry those later.
                            for retry in ["refile", "summarize"] {
                                self.tried.insert((dir.clone(), retry), Instant::now());
                            }
                        }
                    }
                }
                Err(e) => warn!("cannot check the transcriber: {e}"),
            }
            self.job = None;
            self.last_scan = None; // look for the next one straight away
        }
        if !allowed {
            return;
        }
        let due = scan_now || self.last_scan.is_none_or(|t| t.elapsed() >= Self::SCAN_EVERY);
        if !due {
            return;
        }
        self.last_scan = Some(Instant::now());
        let Some((dir, verb)) = self.next_job(audio_dir) else {
            return;
        };
        if !self.exe.is_file() {
            if !self.missing_exe_logged {
                error!("cannot transcribe: {} is missing", self.exe.display());
                self.missing_exe_logged = true;
            }
            return;
        }
        let spawned = std::process::Command::new(&self.exe)
            .arg(verb)
            .arg(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .hidden_low_priority()
            .spawn();
        match spawned {
            Ok(child) => {
                info!("{verb} {}", dir.file_name().unwrap_or_default().to_string_lossy());
                self.job = Some((dir, child, verb));
            }
            Err(e) => error!("cannot start the transcriber: {e}"),
        }
    }

    /// The oldest call waiting for transcription; otherwise a recent call that was filed
    /// while the calendar was unreachable (every 30 min); otherwise the newest call without a
    /// summary (every 6 h, so a model that fails doesn't keep the GPU busy).
    fn next_job(&mut self, audio_dir: &Path) -> Option<(PathBuf, &'static str)> {
        let mut calls: Vec<(PathBuf, CallMeta)> = std::fs::read_dir(audio_dir)
            .ok()?
            .flatten()
            .filter_map(|e| CallMeta::load(&e.path()).ok().map(|meta| (e.path(), meta)))
            .collect();
        calls.sort_by(|a, b| a.0.cmp(&b.0));
        // While the speech models are still downloading (the first start on a Mac), recorded
        // calls wait for them instead of failing. Calls that failed for that reason go again.
        if crate::transcribe::models_ready(&paths::models_dir()) {
            for (dir, meta) in &mut calls {
                if meta.status == CallStatus::Failed
                    && meta.error.as_deref().is_some_and(|e| e.contains(crate::transcribe::MODEL_MISSING))
                {
                    info!("call {}: the models are there now; transcribing it again", meta.id);
                    meta.status = CallStatus::Recorded;
                    meta.error = None;
                    let _ = meta.save(dir);
                }
            }
            if let Some((dir, _)) = calls.iter().find(|(_, m)| m.status == CallStatus::Recorded) {
                return Some((dir.clone(), "process"));
            }
        } else if calls.iter().any(|(_, m)| m.status == CallStatus::Recorded) && !self.waiting_logged {
            info!("a recorded call waits for the speech models to download");
            self.waiting_logged = true;
        }
        let due = |tried: &HashMap<(PathBuf, &'static str), Instant>, dir: &Path, verb, every: Duration| {
            tried
                .get(&(dir.to_path_buf(), verb))
                .is_none_or(|t| t.elapsed() >= every)
        };
        let recent = Local::now() - chrono::Duration::days(3);
        let refile = calls.iter().find(|(dir, m)| {
            crate::outlook::AVAILABLE
                && m.status == CallStatus::Filed
                && m.started > recent
                && m.filing.as_ref().is_some_and(|f| !f.calendar_checked)
                && due(&self.tried, dir, "refile", Duration::from_secs(30 * 60))
        });
        let summaries_on = Config::load_or_create().is_ok_and(|c| c.summary.enabled);
        let month = Local::now() - chrono::Duration::days(30);
        let summarize = || {
            calls.iter().rev().find(|(dir, m)| {
                summaries_on
                    && m.status == CallStatus::Filed
                    && m.summary.is_none()
                    && m.started > month
                    && dir.join(crate::pipeline::TURNS_FILE).is_file()
                    && due(&self.tried, dir, "summarize", Duration::from_secs(6 * 3600))
            })
        };
        let (dir, verb) = match refile {
            Some((dir, _)) => (dir.clone(), "refile"),
            None => (summarize()?.0.clone(), "summarize"),
        };
        self.tried.insert((dir.clone(), verb), Instant::now());
        Some((dir, verb))
    }
}

/// A recording started with Record now. It records the mic and all audio, and ends when the
/// user stops it, or, when it was started during a call, once that call has ended.
struct Manual {
    /// A meeting app or browser held a mic while it ran: end with that call.
    follows_call: bool,
    last_call_seen: Duration,
}

/// The browser that holds the mic, and whether the user was told they can record it.
struct BrowserCall {
    since: Duration,
    last_seen: Duration,
    offered: bool,
}

/// What `config.toml` says about recording, read again every 30 s.
struct Watch {
    apps: Vec<String>,
    shortcut: String,
    read: Option<Instant>,
}

impl Watch {
    fn refresh(&mut self) {
        if self.read.is_some_and(|t| t.elapsed() < Duration::from_secs(30)) {
            return;
        }
        self.read = Some(Instant::now());
        match Config::load_or_create() {
            Ok(config) => {
                self.apps = config.watch_apps;
                self.shortcut = config.record_shortcut;
            }
            Err(e) => warn!("config: {e:#}"),
        }
    }

    /// "To record this call, press Control+Option+R or choose Record now in Prammm's menu bar menu."
    fn how_to_record(&self) -> String {
        let place = menu_place();
        match crate::shortcut::parse(&self.shortcut) {
            Ok(Some(_)) => tr!(
                "To record this call, press {} or choose Record now in Prammm's {place} menu.",
                "Druk op {} of kies Nu opnemen in het Prammm-menu in {place} om dit gesprek op te nemen.",
                crate::shortcut::display(&self.shortcut)
            ),
            _ => tr!(
                "To record this call, choose Record now in Prammm's {place} menu.",
                "Kies Nu opnemen in het Prammm-menu in {place} om dit gesprek op te nemen."
            ),
        }
    }

    /// "To stop, press Control+Option+R again or choose Stop in Prammm's menu bar menu."
    fn how_to_stop(&self) -> String {
        let place = menu_place();
        match crate::shortcut::parse(&self.shortcut) {
            Ok(Some(_)) => tr!(
                "To stop, press {} again or choose Stop in Prammm's {place} menu.",
                "Druk nog een keer op {} of kies Stoppen in het Prammm-menu in {place} om te stoppen.",
                crate::shortcut::display(&self.shortcut)
            ),
            _ => tr!(
                "To stop, choose Stop in Prammm's {place} menu.",
                "Kies Stoppen in het Prammm-menu in {place} om te stoppen."
            ),
        }
    }
}

/// Where the Prammm icon is.
fn menu_place() -> String {
    if cfg!(target_os = "macos") {
        tr!("menu bar", "de menubalk")
    } else {
        tr!("tray", "het systeemvak")
    }
}

/// Something the user should see as a notification.
pub type Notify = Box<dyn Fn(&str) + Send>;

pub fn run(commands: Receiver<Command>, status: Sender<Status>, notify: Notify) -> Result<()> {
    #[cfg(windows)]
    wasapi::initialize_mta().ok()?;
    let audio_dir = paths::audio_dir();
    std::fs::create_dir_all(&audio_dir)?;
    for id in recorder::recover_interrupted(&audio_dir) {
        warn!("call {id} was interrupted by a crash or forced quit; kept what was recorded");
    }

    let clock = Instant::now();
    let mut detector = Detector::new(CONFIRM_AFTER, END_AFTER);
    let mut table = ProcessTable::new();
    let mut current: Option<CallRecording> = None;
    let mut manual: Option<Manual> = None;
    let mut browser: Option<BrowserCall> = None;
    let mut watch = Watch {
        apps: Config::default().watch_apps,
        shortcut: Config::default().record_shortcut,
        read: None,
    };
    let mut paused = false;
    let mut last_status = None;
    let mut poll_errors = 0u32;
    let mut worker = Worker::new();
    let mut polls_in_call = 0u32;
    let mut last_cleanup: Option<Instant> = None;
    let mut last_call = Call::default();
    let mut recording_app: &'static str = "";
    info!("service started");

    loop {
        match commands.recv_timeout(POLL_INTERVAL) {
            Ok(command) => {
                // Asked again and again until it suits.
                if command != Command::QuitForUpdate {
                    info!("command {command:?}");
                }
                let now = clock.elapsed();
                match command {
                    Command::Pause => {
                        paused = true;
                        if let Some(call) = current.take() {
                            finish(call);
                        }
                        manual = None;
                        detector.reset();
                    }
                    Command::Resume => {
                        paused = false;
                        detector.reset();
                    }
                    Command::StopCurrent => {
                        if let Some(call) = current.take() {
                            finish(call);
                            manual = None;
                            detector.dismiss(now);
                        }
                    }
                    Command::DiscardCurrent => {
                        if let Some(call) = current.take() {
                            if let Err(e) = call.discard() {
                                error!("discard failed: {e:#}");
                            }
                            manual = None;
                            detector.dismiss(now);
                        }
                    }
                    Command::RecordNow => {
                        if current.is_none() {
                            // The mic of the call in progress, if any; the others are all audio.
                            let devices = Call {
                                mic_device_id: last_call.mic_device_id.clone(),
                                ..Call::default()
                            };
                            match CallRecording::start(&audio_dir, &devices) {
                                Ok(call) => {
                                    info!("call {}: Record now", call.id());
                                    current = Some(call);
                                    manual = Some(Manual {
                                        follows_call: last_call.in_call(),
                                        last_call_seen: now,
                                    });
                                    detector.dismiss(now);
                                    browser = None;
                                    recording_app = "";
                                    notify(&tr!(
                                        "Recording your mic and all audio. {}",
                                        "Je microfoon en alle audio worden opgenomen. {}",
                                        watch.how_to_stop()
                                    ));
                                }
                                Err(e) => {
                                    error!("cannot start recording: {e:#}");
                                    notify(&tr!("Could not start recording: {e}", "Opnemen is niet gestart: {e}"));
                                }
                            }
                        }
                    }
                    Command::QuitForUpdate => {
                        // Not while paused either: a restart would start recording again.
                        let quiet = current.is_none() && worker.job.is_none() && !paused;
                        if quiet && poll_errors == 0 && !last_call.in_call() {
                            info!("service stopped for an update");
                            return Ok(());
                        }
                    }
                    Command::Quit => {
                        if let Some(call) = current.take() {
                            finish(call);
                        }
                        worker.stop();
                        info!("service stopped");
                        return Ok(());
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                if let Some(call) = current.take() {
                    finish(call);
                }
                return Ok(());
            }
        }

        watch.refresh();
        let mut call_ended = false;
        // Polled while paused too: a Record now recording follows the call it was started in.
        let polled = match sessions::poll(&mut table, &watch.apps) {
            Ok(call) => {
                poll_errors = 0;
                last_call = call.clone();
                Some(call)
            }
            Err(e) => {
                // A device appearing or vanishing mid-enumeration; try again next poll.
                poll_errors += 1;
                if poll_errors == 1 || poll_errors.is_multiple_of(30) {
                    warn!("cannot read audio sessions ({poll_errors}x): {e:#}");
                }
                None
            }
        };
        if let Some(polled) = polled {
            let now = clock.elapsed();
            if let Some(m) = manual.as_mut() {
                // Record now: no app to follow, only a capture that died to replace.
                if polled.in_call() {
                    m.follows_call = true;
                    m.last_call_seen = now;
                }
                let ended = m.follows_call && now.saturating_sub(m.last_call_seen) >= END_AFTER;
                if let Some(call) = current.as_mut() {
                    if ended {
                        info!("call {}: the call it recorded has ended", call.id());
                        finish(current.take().expect("a recording"));
                        manual = None;
                        call_ended = true;
                    } else if let Err(e) = call.follow(&Call::default()) {
                        warn!("call {}: {e:#}", call.id());
                    }
                }
                // Keep the detector off the call this recording already has.
                if polled.in_call() {
                    detector.dismiss(now);
                }
            } else if !paused {
                match detector.update(now, polled.records_by_itself()) {
                    Some(Event::Begin) => match CallRecording::start(&audio_dir, &polled) {
                        Ok(call) => {
                            info!("call {}: {} holds the mic", call.id(), polled.app_name());
                            current = Some(call);
                            recording_app = polled.app_name();
                        }
                        Err(e) => {
                            error!("cannot start recording: {e:#}");
                            notify(&tr!("Could not start recording: {e}", "Opnemen is niet gestart: {e}"));
                            detector.dismiss(now);
                        }
                    },
                    Some(Event::Confirm) => notify(&tr!("Recording this {} call", "Dit {}-gesprek wordt opgenomen", polled.app_name())),
                    Some(Event::End { confirmed }) => {
                        if let Some(call) = current.take() {
                            if confirmed {
                                finish(call);
                                call_ended = true;
                            } else if let Err(e) = call.discard() {
                                error!("discard of a short call failed: {e:#}");
                            }
                        }
                    }
                    None => {}
                }
                if let Some(call) = current.as_mut()
                    && polled.records_by_itself()
                {
                    if let Err(e) = call.follow(&polled) {
                        warn!("call {}: {e:#}", call.id());
                    }
                    // The meeting window's title names the meeting; check it every 10 s. The
                    // window belongs to the app's main process, which the per-poll refresh
                    // (audio session owners only) doesn't see, so refresh all processes first.
                    if cfg!(windows)
                        && polls_in_call.is_multiple_of(5)
                        && let Some(app) = polled.app
                    {
                        table.refresh();
                        call.note_window_titles(windows_titles::window_titles(&table.pids_named(app.exes)));
                    }
                    polls_in_call += 1;
                } else if current.is_none() {
                    polls_in_call = 0;
                }
            }

            // A browser that holds the mic for a while: say how to record it, once per call.
            if current.is_none() && polled.in_browser() && !paused {
                let b = browser.get_or_insert(BrowserCall { since: now, last_seen: now, offered: false });
                b.last_seen = now;
                if !b.offered && now.saturating_sub(b.since) >= CONFIRM_AFTER {
                    b.offered = true;
                    notify(&tr!(
                        "{} is using your mic. {}",
                        "{} gebruikt je microfoon. {}",
                        polled.app_name(),
                        watch.how_to_record()
                    ));
                }
            } else if browser.as_ref().is_some_and(|b| now.saturating_sub(b.last_seen) >= END_AFTER) {
                browser = None;
            }
        }

        // Transcribe only between calls, so a call never competes with the transcriber.
        worker.tick(&audio_dir, current.is_none(), call_ended, &notify);

        if last_cleanup.is_none_or(|t: Instant| t.elapsed() >= Duration::from_secs(6 * 3600)) {
            last_cleanup = Some(Instant::now());
            match Config::load_or_create() {
                Ok(config) => {
                    let deleted = delete_old_audio(&audio_dir, config.retention_days);
                    if deleted > 0 {
                        info!("deleted {deleted} old recording file(s)");
                    }
                }
                Err(e) => warn!("config: {e:#}"),
            }
        }

        let now_status = match (&current, paused) {
            (Some(call), _) => Status::Recording {
                since: call.started(),
                what: recording_app.to_string(),
            },
            (None, true) => Status::Paused,
            (None, false) => match worker.current() {
                Some("process") => Status::Transcribing,
                Some("summarize") => Status::Summarizing,
                _ => Status::Idle,
            },
        };
        if last_status.as_ref() != Some(&now_status) {
            let _ = status.send(now_status.clone());
            last_status = Some(now_status);
        }
    }
}

fn finish(call: CallRecording) {
    if let Err(e) = call.finish() {
        error!("cannot finish call: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recorder::PartMeta;

    fn call(root: &Path, id: &str, days_ago: i64, status: CallStatus) -> PathBuf {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("part-01.opus"), b"x").unwrap();
        std::fs::write(dir.join("transcript.md"), b"x").unwrap();
        let meta = CallMeta {
            id: id.into(),
            started: Local::now() - chrono::Duration::days(days_ago),
            ended: None,
            status,
            parts: vec![PartMeta {
                file: "part-01.opus".into(),
                offset_seconds: 0.0,
                mic: String::new(),
                output: String::new(),
                seconds: None,
            }],
            error: None,
            window_titles: Vec::new(),
            filing: None,
            summary: None,
            summary_error: None,
            title_override: None,
            folder_override: None,
        };
        meta.save(&dir).unwrap();
        dir
    }

    #[test]
    fn old_audio_of_filed_calls_is_deleted() {
        let root = std::env::temp_dir().join(format!("prammm-retention-{}", std::process::id()));
        let old = call(&root, "old", 20, CallStatus::Filed);
        let new = call(&root, "new", 2, CallStatus::Filed);
        let unfiled = call(&root, "unfiled", 20, CallStatus::Transcribed);
        assert_eq!(delete_old_audio(&root, 14), 1);
        assert!(!old.join("part-01.opus").exists());
        assert!(old.join("transcript.md").exists());
        assert!(new.join("part-01.opus").exists());
        assert!(unfiled.join("part-01.opus").exists());
        assert_eq!(delete_old_audio(&root, 0), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn done_messages() {
        let root = std::env::temp_dir().join(format!("prammm-done-{}", std::process::id()));
        let dir = call(&root, "c", 0, CallStatus::Filed);
        let mut meta = CallMeta::load(&dir).unwrap();
        meta.filing = Some(crate::organize::Filing { project: "inbox".into(), ..Default::default() });
        assert_eq!(done_message(&meta), "Transcript ready in the meetings inbox");
        meta.filing = Some(crate::organize::Filing {
            project: "Acme".into(),
            title: Some("Kick-off".into()),
            title_source: "calendar".into(),
            ..Default::default()
        });
        assert_eq!(done_message(&meta), "Transcript ready: Kick-off (in Acme)");
        meta.status = CallStatus::Failed;
        assert!(done_message(&meta).starts_with("Could not"));
        let _ = std::fs::remove_dir_all(root);
    }
}
