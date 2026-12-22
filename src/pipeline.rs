//! After a call: transcribe every part, clean up the turns, write the transcript,
//! then compress the audio. Runs as `prammm process <call dir>` in its own low-priority process.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use anyhow::{Context, Result};
use log::{info, warn};

use crate::config::Config;
use crate::recorder::{CallMeta, CallStatus};
use crate::platform::Background;
use crate::{organize, paths, summarize};
use crate::transcribe::{self, Engine, Speaker, Turn};

pub const TRANSCRIPT_FILE: &str = "transcript.md";
pub const TURNS_FILE: &str = "turns.json";

/// Transcribes a recorded call in `dir`. Calls in any other state are left alone.
pub fn process_call(dir: &Path, threads: i32) -> Result<()> {
    let mut meta = CallMeta::load(dir).context("cannot read call.json")?;
    if meta.status != CallStatus::Recorded {
        info!("call {}: status {:?}, nothing to do", meta.id, meta.status);
        return Ok(());
    }
    meta.status = CallStatus::Transcribing;
    meta.save(dir)?;

    match transcribe_call(dir, &meta, threads) {
        Ok(turns) => {
            write_transcript(dir, &meta, &turns)?;
            meta.status = CallStatus::Transcribed;
            meta.error = None;
            meta.save(dir)?;
            compress_audio(dir, &mut meta);
            meta.save(dir)?;
            // A missing summary doesn't stop the filing; the service tries again later.
            if let Err(e) = add_summary(dir, &turns) {
                warn!("call {}: no summary: {e:#}", meta.id);
            }
            file(dir)
        }
        Err(e) => {
            meta.status = CallStatus::Failed;
            meta.error = Some(format!("transcription: {e:#}"));
            meta.save(dir)?;
            Err(e)
        }
    }
}

/// Files (or re-files) a transcribed call. A failure leaves the call `Transcribed` with the error.
pub fn file(dir: &Path) -> Result<()> {
    let result = Config::load_or_create().and_then(|config| organize::file_call(dir, &config));
    let mut meta = CallMeta::load(dir)?;
    match result {
        Ok(_) => {
            meta.status = CallStatus::Filed;
            meta.error = None;
            meta.save(dir)
        }
        Err(e) => {
            meta.status = CallStatus::Transcribed;
            meta.error = Some(format!("filing: {e:#}"));
            meta.save(dir)?;
            Err(e)
        }
    }
}

/// Summarises a transcribed call again and files it with the summary.
pub fn summarize_call(dir: &Path) -> Result<()> {
    let turns: Vec<Turn> = serde_json::from_str(
        &std::fs::read_to_string(dir.join(TURNS_FILE)).context("no turns.json: transcribe first")?,
    )?;
    add_summary(dir, &turns)?;
    let meta = CallMeta::load(dir)?;
    if matches!(meta.status, CallStatus::Filed | CallStatus::Transcribed) {
        file(dir)?;
    }
    Ok(())
}

/// Asks the local model for a summary and stores it (or the error) in call.json.
fn add_summary(dir: &Path, turns: &[Turn]) -> Result<()> {
    let config = Config::load_or_create()?;
    if !config.summary.enabled {
        return Ok(());
    }
    let result = summarize::summarize(turns, &config.summary);
    let mut meta = CallMeta::load(dir)?;
    match result {
        Ok(summary) => {
            meta.summary = Some(summary);
            meta.summary_error = None;
            meta.save(dir)
        }
        Err(e) => {
            meta.summary_error = Some(format!("{e:#}"));
            meta.save(dir)?;
            Err(e)
        }
    }
}

fn transcribe_call(dir: &Path, meta: &CallMeta, threads: i32) -> Result<Vec<Turn>> {
    let started = Instant::now();
    let engine = Engine::new(&paths::models_dir(), threads)?;
    let mut turns = Vec::new();
    let mut audio_seconds = 0.0;
    for part in &meta.parts {
        let path = dir.join(&part.file);
        if path.extension().and_then(|e| e.to_str()) != Some("wav") {
            continue;
        }
        let mut channels = match transcribe::read_wav(&path) {
            Ok(channels) => channels,
            Err(e) => {
                warn!("call {}: skipping {}: {e:#}", meta.id, part.file);
                continue;
            }
        };
        // macOS records the mic without echo cancelling: take what the speakers played out
        // of it here, so the others don't show up under "Me" too. The audio file stays as is.
        if crate::echo::NEEDED && channels.len() >= 2 {
            let started = Instant::now();
            channels[0] = crate::echo::cancel(&channels[0], &channels[1]);
            info!("call {}: echo removed from {} in {:.1} s", meta.id, part.file, started.elapsed().as_secs_f64());
        }
        audio_seconds += channels[0].len() as f64 / crate::capture::SAMPLE_RATE as f64;
        for (ch, samples) in channels.iter().enumerate().take(2) {
            let speaker = if ch == 0 { Speaker::Me } else { Speaker::Others };
            for mut turn in engine.transcribe(samples, speaker)? {
                turn.start += part.offset_seconds;
                turn.end += part.offset_seconds;
                turns.push(turn);
            }
        }
    }
    let raw = turns.len();
    let turns = join_turns(drop_echo(transcribe::merge(turns)));
    info!(
        "call {}: {:.0} s of audio in {:.0} s, {} segments -> {} turns",
        meta.id,
        audio_seconds,
        started.elapsed().as_secs_f64(),
        raw,
        turns.len()
    );
    Ok(turns)
}

/// Drops my turns that are the call audio coming back through my mic (speakers, no headset).
/// A turn is echo when most of its words were said by the others at the same moment.
pub fn drop_echo(turns: Vec<Turn>) -> Vec<Turn> {
    const SLACK: f64 = 1.0;
    let others: Vec<&Turn> = turns.iter().filter(|t| t.speaker == Speaker::Others).collect();
    let is_echo = |me: &Turn| {
        let mine = words(&me.text);
        if mine.len() < 2 {
            // One-word turns ("yes", "mm") can't be judged; keep them unless they overlap an
            // identical word.
            return others.iter().any(|o| {
                overlaps(me, o, SLACK) && words(&o.text).iter().any(|w| mine.contains(w))
            });
        }
        let mut heard: HashMap<String, usize> = HashMap::new();
        for other in others.iter().filter(|o| overlaps(me, o, SLACK)) {
            for word in words(&other.text) {
                *heard.entry(word).or_default() += 1;
            }
        }
        let mut shared = 0;
        for word in &mine {
            if let Some(count) = heard.get_mut(word)
                && *count > 0
            {
                *count -= 1;
                shared += 1;
            }
        }
        shared as f64 / mine.len() as f64 >= 0.6
    };
    let echo: Vec<bool> = turns
        .iter()
        .map(|t| t.speaker == Speaker::Me && is_echo(t))
        .collect();
    turns
        .into_iter()
        .zip(echo)
        .filter_map(|(turn, echo)| (!echo).then_some(turn))
        .collect()
}

/// Joins a speaker's back-to-back segments into one paragraph.
pub fn join_turns(turns: Vec<Turn>) -> Vec<Turn> {
    const MAX_GAP: f64 = 1.5;
    const MAX_CHARS: usize = 700;
    let mut out: Vec<Turn> = Vec::new();
    for turn in turns {
        if let Some(last) = out.last_mut()
            && last.speaker == turn.speaker
            && turn.start - last.end <= MAX_GAP
            && last.text.len() + turn.text.len() < MAX_CHARS
        {
            last.text.push(' ');
            last.text.push_str(&turn.text);
            last.end = last.end.max(turn.end);
            continue;
        }
        out.push(turn);
    }
    out
}

fn overlaps(a: &Turn, b: &Turn, slack: f64) -> bool {
    a.start < b.end + slack && b.start < a.end + slack
}

fn words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

fn write_transcript(dir: &Path, meta: &CallMeta, turns: &[Turn]) -> Result<()> {
    std::fs::write(dir.join(TURNS_FILE), serde_json::to_string_pretty(turns)?)?;
    let minutes = meta
        .ended
        .map(|end| (end - meta.started).num_minutes())
        .unwrap_or(0);
    let mut text = format!(
        "# Call {} ({} min)\n\n",
        meta.started.format("%Y-%m-%d %H:%M"),
        minutes
    );
    text.push_str(&render_turns(turns));
    std::fs::write(dir.join(TRANSCRIPT_FILE), text)?;
    Ok(())
}

pub fn render_turns(turns: &[Turn]) -> String {
    let mut text = String::new();
    for turn in turns {
        text.push_str(&format!(
            "**[{}] {}:** {}\n\n",
            transcribe::format_time(turn.start),
            turn.speaker.label(),
            turn.text
        ));
    }
    text
}

/// WAV → Opus (about 1/20 the size). Keeps the WAV if ffmpeg is missing or fails.
fn compress_audio(dir: &Path, meta: &mut CallMeta) {
    for part in &mut meta.parts {
        let wav = dir.join(&part.file);
        if wav.extension().and_then(|e| e.to_str()) != Some("wav") || !wav.is_file() {
            continue;
        }
        let opus = wav.with_extension("opus");
        let status = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-y", "-i"])
            .arg(&wav)
            .args(["-c:a", "libopus", "-b:a", "32k"])
            .arg(&opus)
            .hidden()
            .status();
        match status {
            Ok(s) if s.success() && opus.is_file() => {
                if std::fs::remove_file(&wav).is_ok() {
                    part.file = opus
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                }
            }
            Ok(s) => warn!("call {}: ffmpeg failed ({s}); kept {}", meta.id, part.file),
            Err(e) => warn!("call {}: ffmpeg not available ({e}); kept {}", meta.id, part.file),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(speaker: Speaker, start: f64, end: f64, text: &str) -> Turn {
        Turn {
            speaker,
            start,
            end,
            text: text.to_string(),
        }
    }

    #[test]
    fn echo_of_the_call_is_dropped() {
        let turns = vec![
            turn(Speaker::Others, 3.0, 6.0, "Good morning everyone. Thanks for joining."),
            turn(Speaker::Me, 3.1, 6.2, "Good morning, everyone. Thanks for joining."),
            turn(Speaker::Me, 8.0, 10.0, "I have a question about the budget."),
        ];
        let kept = drop_echo(turns);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[1].text, "I have a question about the budget.");
    }

    #[test]
    fn talking_over_someone_is_kept() {
        let turns = vec![
            turn(Speaker::Others, 0.0, 5.0, "so the plan for next week is to finish the report"),
            turn(Speaker::Me, 2.0, 4.0, "sorry can I interrupt for a second"),
        ];
        assert_eq!(drop_echo(turns).len(), 2);
    }

    #[test]
    fn partial_echo_still_counts() {
        // The mic only picked up the second half of a long sentence.
        let turns = vec![
            turn(Speaker::Others, 10.0, 14.0, "First, the risk register needs two new fields, one for the owner and one for the review date."),
            turn(Speaker::Me, 12.0, 14.5, "one for the owner and one for the property"),
        ];
        assert_eq!(drop_echo(turns).len(), 1);
    }

    #[test]
    fn back_to_back_segments_join() {
        let joined = join_turns(vec![
            turn(Speaker::Me, 0.0, 2.0, "Hello."),
            turn(Speaker::Me, 2.5, 4.0, "How are you?"),
            turn(Speaker::Others, 4.5, 5.0, "Fine."),
            turn(Speaker::Me, 9.0, 10.0, "Good."),
        ]);
        assert_eq!(joined.len(), 3);
        assert_eq!(joined[0].text, "Hello. How are you?");
        assert_eq!(joined[0].end, 4.0);
    }
}
