//! The calendar from the open Outlook desktop app (classic Outlook, through COM).
//! Runs a small PowerShell script (COM automation); nothing goes over the network.
//! Windows only: Outlook for Mac has no such interface, so on macOS calls are filed without it.

#[cfg(windows)]
use std::path::PathBuf;
#[cfg(windows)]
use std::process::{Command, Stdio};
#[cfg(windows)]
use std::time::{Duration, Instant};

#[cfg(windows)]
use anyhow::Context;
use anyhow::{Result, bail};
use serde::Deserialize;

#[cfg(windows)]
use crate::paths;
#[cfg(windows)]
use crate::platform::Background;

/// Whether this system has the Outlook calendar.
pub const AVAILABLE: bool = cfg!(windows);

/// A calendar event, as the Outlook script writes it.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Meeting {
    pub title: String,
    pub start: String,
    pub end: String,
    #[serde(default)]
    pub all_day: bool,
    #[serde(default)]
    pub organizer: Option<String>,
    #[serde(default)]
    pub join_url: Option<String>,
    /// True when someone in your own organisation organised it.
    #[serde(default)]
    pub organizer_internal: Option<bool>,
}

#[cfg(windows)]
const SCRIPT: &str = include_str!("outlook_calendar.ps1");
#[cfg(windows)]
const TIMEOUT: Duration = Duration::from_secs(60);

/// Meetings between two RFC 3339 times. Fails when Outlook is not open.
#[cfg(not(windows))]
pub fn list_meetings(_from: &str, _to: &str) -> Result<Vec<Meeting>> {
    bail!("the Outlook calendar can only be read on Windows")
}

/// Meetings between two RFC 3339 times. Fails when Outlook is not open.
#[cfg(windows)]
pub fn list_meetings(from: &str, to: &str) -> Result<Vec<Meeting>> {
    let dir = paths::local_dir();
    std::fs::create_dir_all(&dir)?;
    let script = dir.join("outlook-calendar.ps1");
    if std::fs::read_to_string(&script).ok().as_deref() != Some(SCRIPT) {
        std::fs::write(&script, SCRIPT)?;
    }
    let out = temp_file();
    let _ = std::fs::remove_file(&out);

    let mut child = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-FromText")
        .arg(from)
        .arg("-ToText")
        .arg(to)
        .arg("-OutFile")
        .arg(&out)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .hidden()
        .spawn()
        .context("cannot start PowerShell")?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > TIMEOUT {
            let _ = child.kill();
            bail!("Outlook did not answer within {} s", TIMEOUT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    match status.code() {
        Some(0) => {}
        Some(2) => bail!("Outlook is not open"),
        _ => bail!("reading the Outlook calendar failed ({status})"),
    }
    let text = std::fs::read_to_string(&out).context("Outlook wrote no result")?;
    let _ = std::fs::remove_file(&out);
    parse(&text)
}

#[cfg(windows)]
fn temp_file() -> PathBuf {
    std::env::temp_dir().join(format!("prammm-outlook-{}.json", std::process::id()))
}

pub fn parse(text: &str) -> Result<Vec<Meeting>> {
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.is_empty() || text == "null" {
        return Ok(Vec::new());
    }
    Ok(serde_json::from_str(text)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_script_output() {
        let text = "\u{feff}[{\"title\":\"Weekly\",\"start\":\"2026-12-15T11:30:00+01:00\",\"end\":\"2026-12-15T12:00:00+01:00\",\"all_day\":false,\"organizer\":\"A B\",\"join_url\":\"https://teams.microsoft.com/meet/1?p=x\",\"organizer_internal\":true},{\"title\":\"Lunch\",\"start\":\"2026-12-15T12:00:00+01:00\",\"end\":\"2026-12-15T13:00:00+01:00\",\"all_day\":false,\"organizer\":\"\",\"join_url\":null,\"organizer_internal\":null}]";
        let meetings = parse(text).unwrap();
        assert_eq!(meetings.len(), 2);
        assert_eq!(meetings[0].organizer_internal, Some(true));
        assert!(meetings[1].join_url.is_none());
        assert!(parse("").unwrap().is_empty());
        assert!(parse("[]").unwrap().is_empty());
    }
}
