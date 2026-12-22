//! `prammm mcp`: a read-only MCP server over stdio, so Claude can list, search and read meetings.
//!
//! JSON-RPC 2.0 with one message per line (the MCP stdio transport). Only protocol messages
//! may go to stdout. Nothing is written to disk and nothing is logged: transcripts stay out of
//! the log file.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{Duration, Local, NaiveDate};
use serde_json::{Value, json};

use crate::pipeline::TURNS_FILE;
use crate::recorder::{CallMeta, CallStatus};
use crate::transcribe::{Turn, format_time};

/// Protocol versions this server can speak; the client's choice is echoed when it is one of them.
const PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
const DEFAULT_PROTOCOL: &str = "2025-06-18";

const INSTRUCTIONS: &str = "Prammm records the user's Teams calls on this PC and transcribes them locally. \
In transcripts, \"Me\" is the user (their microphone) and \"Others\" is everyone else in the call on one \
channel: Prammm does not tell the other people apart. Speech recognition can mishear names and numbers, \
so check them before you repeat them. Titles and summaries were written by a small local model; a title \
from the calendar is reliable. Start with list_meetings or search_meetings, then get_meeting for the \
summary and actions. Ask for the transcript only when the summary is not enough.";

/// The call folders under `%LOCALAPPDATA%\prammm\audio`.
pub struct Library {
    audio_dir: PathBuf,
}

struct Call {
    dir: PathBuf,
    meta: CallMeta,
}

impl Call {
    fn minutes(&self) -> i64 {
        let end = self.meta.ended.unwrap_or_else(Local::now);
        (end - self.meta.started).num_minutes().max(0)
    }

    fn folder(&self) -> String {
        match self.meta.filing.as_ref().map(|f| f.project.as_str()) {
            Some("inbox") => "Inbox".into(),
            Some("internal") => "Internal".into(),
            Some(client) => client.into(),
            None => "not filed".into(),
        }
    }

    fn turns(&self) -> Option<Vec<Turn>> {
        let text = std::fs::read_to_string(self.dir.join(TURNS_FILE)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Why the call has no transcript or summary yet, if so.
    fn state_note(&self) -> Option<String> {
        match self.meta.status {
            CallStatus::Recording => Some("being recorded now".into()),
            CallStatus::Recorded => Some("waiting to be transcribed".into()),
            CallStatus::Transcribing => Some("being transcribed".into()),
            CallStatus::Failed => Some(format!(
                "failed: {}",
                self.meta.error.as_deref().unwrap_or("unknown error")
            )),
            CallStatus::Transcribed | CallStatus::Filed if self.meta.summary.is_none() => {
                Some("no summary yet".into())
            }
            _ => None,
        }
    }

    /// One line for a list: id, when, length, folder, title.
    fn line(&self) -> String {
        let mut line = format!(
            "- {} · {}, {} min · {} · {}",
            self.meta.id,
            self.meta.started.format("%a %-d %b %Y %H:%M"),
            self.minutes(),
            self.folder(),
            self.meta.display_title()
        );
        if let Some(note) = self.state_note() {
            line.push_str(&format!(" ({note})"));
        }
        line
    }
}

impl Library {
    pub fn new(audio_dir: PathBuf) -> Self {
        Self { audio_dir }
    }

    /// Calls that started in the last `days` days, newest first.
    fn calls(&self, days: i64) -> Vec<Call> {
        let since = Local::now() - Duration::days(days);
        let mut calls: Vec<Call> = std::fs::read_dir(&self.audio_dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .filter_map(|dir| CallMeta::load(&dir).ok().map(|meta| Call { dir, meta }))
                    .filter(|c| c.meta.started >= since)
                    .collect()
            })
            .unwrap_or_default();
        calls.sort_by(|a, b| b.meta.started.cmp(&a.meta.started));
        calls
    }

    fn call(&self, id: &str) -> Result<Call> {
        let id = id.trim();
        let plain = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        let dir = self.audio_dir.join(id);
        if !plain || !dir.is_dir() {
            bail!("no meeting with id {id:?}; use list_meetings or search_meetings to find the id");
        }
        let meta = CallMeta::load(&dir).with_context(|| format!("cannot read meeting {id}"))?;
        Ok(Call { dir, meta })
    }
}

/// Answers MCP requests from `input` until it closes.
pub fn serve(library: &Library, input: impl BufRead, mut output: impl Write) -> Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = handle(library, &line) {
            serde_json::to_writer(&mut output, &reply)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
    Ok(())
}

/// The reply to one message, or None for notifications and responses.
fn handle(library: &Library, line: &str) -> Option<Value> {
    let message: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => return Some(error_reply(Value::Null, -32700, &format!("parse error: {e}"))),
    };
    let id = message.get("id")?.clone();
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return Some(error_reply(id, -32600, "invalid request: no method"));
    };
    let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
    let result = match method {
        "initialize" => Ok(initialize(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools() })),
        "tools/call" => call_tool(library, &params),
        _ => return Some(error_reply(id, -32601, &format!("method not found: {method}"))),
    };
    Some(match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(e) => error_reply(id, -32602, &format!("{e:#}")),
    })
}

fn error_reply(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn initialize(params: &Value) -> Value {
    let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
    let version = if PROTOCOL_VERSIONS.contains(&asked) { asked } else { DEFAULT_PROTOCOL };
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "prammm", "title": "Prammm meetings", "version": env!("CARGO_PKG_VERSION") },
        "instructions": INSTRUCTIONS,
    })
}

fn tools() -> Value {
    let read_only = json!({ "readOnlyHint": true, "destructiveHint": false, "openWorldHint": false });
    json!([
        {
            "name": "list_meetings",
            "title": "List meetings",
            "description": "Lists the user's recorded Teams calls, newest first. Each line: meeting id, \
                start, length, folder (a client name, Internal or Inbox) and title. Use the id with get_meeting.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "days": { "type": "integer", "minimum": 1, "maximum": 3650,
                              "description": "How many days back to look. Default 14." },
                    "date": { "type": "string",
                              "description": "Only calls on this day, as YYYY-MM-DD. Overrides days." },
                    "folder": { "type": "string",
                                "description": "Only calls filed in this folder: a client folder name, \
                                    \"internal\" or \"inbox\". Part of the name is enough." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500,
                               "description": "At most this many calls. Default 50." }
                }
            },
            "annotations": read_only,
        },
        {
            "name": "search_meetings",
            "title": "Search meetings",
            "description": "Finds calls whose title, folder, organizer, summary, actions or transcript \
                contain every word of the query (case is ignored). Returns the best matches with the \
                transcript lines where the words occur.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Words to look for, for example a client, \
                        a person or a topic." },
                    "days": { "type": "integer", "minimum": 1, "maximum": 3650,
                              "description": "How many days back to search. Default 90." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50,
                               "description": "At most this many calls. Default 10." }
                },
                "required": ["query"]
            },
            "annotations": read_only,
        },
        {
            "name": "get_meeting",
            "title": "Get meeting",
            "description": "Returns one call: title, time, folder, organizer, the summary and the agreed \
                actions. With transcript=true it also returns the transcript, one line per turn as \
                \"[hh:mm:ss] Me|Others: text\", in parts of about max_chars; call again with the offset \
                it gives to read on.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "The meeting id from list_meetings or \
                        search_meetings, such as 20261215-140212." },
                    "transcript": { "type": "boolean", "description": "Include the transcript. Default false." },
                    "offset": { "type": "integer", "minimum": 0,
                                "description": "First turn of the transcript to return, counted from 0. Default 0." },
                    "max_chars": { "type": "integer", "minimum": 1000, "maximum": 200000,
                                   "description": "About how much transcript text to return. Default 30000." }
                },
                "required": ["id"]
            },
            "annotations": read_only,
        }
    ])
}

fn call_tool(library: &Library, params: &Value) -> Result<Value> {
    let name = params.get("name").and_then(Value::as_str).context("tools/call without a tool name")?;
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
    let outcome = match name {
        "list_meetings" => list_meetings(library, &args),
        "search_meetings" => search_meetings(library, &args),
        "get_meeting" => get_meeting(library, &args),
        _ => bail!("unknown tool: {name}"),
    };
    Ok(match outcome {
        Ok(text) => json!({ "content": [{ "type": "text", "text": text }], "isError": false }),
        Err(e) => json!({ "content": [{ "type": "text", "text": format!("{e:#}") }], "isError": true }),
    })
}

/// An integer argument; numbers sent as strings are accepted too.
fn int_arg(args: &Value, name: &str, default: i64, min: i64, max: i64) -> Result<i64> {
    let value = match args.get(name) {
        None | Some(Value::Null) => return Ok(default),
        Some(Value::Number(n)) => n.as_f64().map(|f| f as i64),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    };
    let value = value.with_context(|| format!("{name} must be a whole number"))?;
    Ok(value.clamp(min, max))
}

fn str_arg<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    args.get(name).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn bool_arg(args: &Value, name: &str) -> bool {
    match args.get(name) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn list_meetings(library: &Library, args: &Value) -> Result<String> {
    let limit = int_arg(args, "limit", 50, 1, 500)? as usize;
    let folder = str_arg(args, "folder").map(fold);
    let (mut calls, span) = match str_arg(args, "date") {
        Some(date) => {
            let day = NaiveDate::parse_from_str(date, "%Y-%m-%d")
                .with_context(|| format!("date must look like 2026-12-15, not {date:?}"))?;
            let days = (Local::now().date_naive() - day).num_days() + 1;
            let calls: Vec<Call> = library
                .calls(days.clamp(1, 3650))
                .into_iter()
                .filter(|c| c.meta.started.date_naive() == day)
                .collect();
            (calls, format!("on {}", day.format("%A %-d %B %Y")))
        }
        None => {
            let days = int_arg(args, "days", 14, 1, 3650)?;
            (library.calls(days), format!("in the last {days} days"))
        }
    };
    if let Some(folder) = &folder {
        calls.retain(|c| fold(&c.folder()).contains(folder.as_str()));
    }
    if calls.is_empty() {
        return Ok(format!("No recorded meetings {span}{}.", folder_note(args)));
    }
    let total = calls.len();
    let mut text = format!(
        "{total} meeting{} {span}{}, newest first:\n\n",
        if total == 1 { "" } else { "s" },
        folder_note(args)
    );
    for call in calls.iter().take(limit) {
        text.push_str(&call.line());
        text.push('\n');
    }
    if total > limit {
        text.push_str(&format!("\n{} more; raise limit to see them.\n", total - limit));
    }
    Ok(text)
}

fn folder_note(args: &Value) -> String {
    str_arg(args, "folder").map(|f| format!(" in folder {f:?}")).unwrap_or_default()
}

/// Lower case with one char per char, so positions in the folded text match the original.
fn fold(text: &str) -> String {
    text.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect()
}

fn search_meetings(library: &Library, args: &Value) -> Result<String> {
    let query = str_arg(args, "query").context("query is empty")?;
    let days = int_arg(args, "days", 90, 1, 3650)?;
    let limit = int_arg(args, "limit", 10, 1, 50)? as usize;
    let words: Vec<String> = fold(query).split_whitespace().map(str::to_string).collect();
    let phrase = words.join(" ");

    struct Hit {
        call: Call,
        score: usize,
        lines: Vec<String>,
    }
    let mut hits = Vec::new();
    for call in library.calls(days) {
        let meta = &call.meta;
        let summary = meta.summary.as_ref();
        let head = fold(&format!(
            "{} {} {} {}",
            meta.display_title(),
            call.folder(),
            meta.filing.as_ref().and_then(|f| f.organizer.as_deref()).unwrap_or(""),
            summary.map(|s| s.summary.as_str()).unwrap_or("")
        ));
        let actions: Vec<&String> = summary.map(|s| s.actions.iter().collect()).unwrap_or_default();
        let turns = call.turns().unwrap_or_default();
        let folded: Vec<String> = turns.iter().map(|t| fold(&t.text)).collect();

        let found = |word: &String| {
            head.contains(word.as_str())
                || actions.iter().any(|a| fold(a).contains(word.as_str()))
                || folded.iter().any(|t| t.contains(word.as_str()))
        };
        if !words.iter().all(found) {
            continue;
        }

        let mut score = 0;
        let mut lines = Vec::new();
        for word in &words {
            if head.contains(word.as_str()) {
                score += 5;
            }
        }
        for action in &actions {
            let a = fold(action);
            if words.iter().any(|w| a.contains(w.as_str())) {
                score += 3;
                if lines.len() < 2 {
                    lines.push(format!("  action: {action}"));
                }
            }
        }
        // Turns with the most query words, phrase matches first; shown in time order.
        let mut ranked: Vec<(usize, usize)> = folded
            .iter()
            .enumerate()
            .filter_map(|(i, t)| {
                let n = words.iter().filter(|w| t.contains(w.as_str())).count();
                let bonus = if words.len() > 1 && t.contains(&phrase) { words.len() } else { 0 };
                (n > 0).then_some((i, n + bonus))
            })
            .collect();
        score += ranked.iter().map(|(_, n)| n).sum::<usize>();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut best: Vec<usize> = ranked.iter().take(3).map(|(i, _)| *i).collect();
        best.sort_unstable();
        for i in best {
            let turn = &turns[i];
            let at = words.iter().filter_map(|w| folded[i].find(w.as_str())).min().unwrap_or(0);
            let at = folded[i][..at].chars().count();
            lines.push(format!(
                "  [{}] {}: {}",
                format_time(turn.start),
                turn.speaker.label(),
                snippet(&turn.text, at, 240)
            ));
        }
        hits.push(Hit { call, score, lines });
    }

    if hits.is_empty() {
        return Ok(format!("No meeting in the last {days} days mentions all of: {query}"));
    }
    hits.sort_by(|a, b| b.score.cmp(&a.score).then(b.call.meta.started.cmp(&a.call.meta.started)));
    let total = hits.len();
    let mut text = format!(
        "{total} meeting{} in the last {days} days mention{} all of: {query}. Best matches first:\n\n",
        if total == 1 { "" } else { "s" },
        if total == 1 { "s" } else { "" }
    );
    for hit in hits.iter().take(limit) {
        text.push_str(&hit.call.line());
        text.push('\n');
        for line in &hit.lines {
            text.push_str(line);
            text.push('\n');
        }
    }
    if total > limit {
        text.push_str(&format!("\n{} more; raise limit to see them.\n", total - limit));
    }
    Ok(text)
}

/// About `width` chars of `text` around the char at `at`.
fn snippet(text: &str, at: usize, width: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= width {
        return text.to_string();
    }
    let start = at.saturating_sub(width / 3).min(chars.len() - width);
    let end = start + width;
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..end]);
    if end < chars.len() {
        out.push('…');
    }
    out
}

fn get_meeting(library: &Library, args: &Value) -> Result<String> {
    let id = str_arg(args, "id").context("id is missing")?;
    let call = library.call(id)?;
    let meta = &call.meta;
    let end = meta.ended.unwrap_or_else(Local::now);
    let mut text = format!("# {}\n\n", meta.display_title());
    text.push_str(&format!("- id: {}\n", meta.id));
    text.push_str(&format!(
        "- when: {}, {}–{} ({} min)\n",
        meta.started.format("%A %-d %B %Y"),
        meta.started.format("%H:%M"),
        end.format("%H:%M"),
        call.minutes()
    ));
    text.push_str(&format!("- folder: {}\n", call.folder()));
    if let Some(filing) = &meta.filing {
        if let Some(organizer) = &filing.organizer {
            text.push_str(&format!("- organizer: {organizer}\n"));
        }
        let source = match filing.title_source.as_str() {
            "manual" => Some("typed by the user".to_string()),
            "calendar" => Some(format!(
                "the calendar ({})",
                filing.calendar.as_deref().unwrap_or("Teams")
            )),
            "ai" => Some("suggested by the local model".to_string()),
            _ => None,
        };
        if let Some(source) = source {
            text.push_str(&format!("- title from: {source}\n"));
        }
        if !filing.candidates.is_empty() {
            text.push_str(&format!(
                "- could also be: {}\n",
                filing.candidates.join("; ")
            ));
        }
        text.push_str(&format!("- transcript file: {}\n", filing.path.display()));
    }
    if let Some(note) = call.state_note() {
        text.push_str(&format!("- status: {note}\n"));
    }

    if let Some(summary) = &meta.summary {
        text.push_str(&format!(
            "\n## Summary (by {} on the user's PC)\n\n{}\n",
            summary.model,
            summary.summary.trim()
        ));
        if !summary.actions.is_empty() {
            text.push_str("\n## Actions\n\n");
            for action in &summary.actions {
                text.push_str(&format!("- {action}\n"));
            }
        }
    } else if let Some(error) = &meta.summary_error {
        text.push_str(&format!("\nNo summary: {error}\n"));
    }

    let Some(turns) = call.turns() else {
        text.push_str("\nNo transcript yet.\n");
        return Ok(text);
    };
    if !bool_arg(args, "transcript") {
        let words: usize = turns.iter().map(|t| t.text.split_whitespace().count()).sum();
        text.push_str(&format!(
            "\nTranscript: {} turns, about {words} words. Call get_meeting with transcript=true to read it.\n",
            turns.len()
        ));
        return Ok(text);
    }
    if turns.is_empty() {
        text.push_str("\n## Transcript\n\nNo speech was recognised.\n");
        return Ok(text);
    }
    let offset = (int_arg(args, "offset", 0, 0, i64::MAX)? as usize).min(turns.len());
    let max_chars = int_arg(args, "max_chars", 30_000, 1000, 200_000)? as usize;
    let mut body = String::new();
    let mut next = offset;
    for turn in &turns[offset..] {
        let line = format!("[{}] {}: {}\n", format_time(turn.start), turn.speaker.label(), turn.text);
        if next > offset && body.len() + line.len() > max_chars {
            break;
        }
        body.push_str(&line);
        next += 1;
    }
    if offset >= turns.len() {
        text.push_str(&format!("\nThe transcript has only {} turns.\n", turns.len()));
        return Ok(text);
    }
    text.push_str(&format!(
        "\n## Transcript (turns {}–{} of {})\n\n{body}",
        offset + 1,
        next,
        turns.len()
    ));
    if next < turns.len() {
        text.push_str(&format!(
            "\nMore: call get_meeting with id={} transcript=true offset={next}.\n",
            meta.id
        ));
    }
    Ok(text)
}

/// Adds Prammm to (or with `exe` None removes it from) the Claude desktop app's config file.
/// Other settings in the file are kept as they are. Returns false when nothing had to change.
pub fn set_desktop_entry(config: &Path, exe: Option<&Path>) -> Result<bool> {
    let text = match std::fs::read_to_string(config) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "{}".into(),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", config.display())),
    };
    let mut root: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .with_context(|| format!("{} is not valid JSON; not changed", config.display()))?;
    let object = root.as_object_mut().context("the config file is not a JSON object")?;
    let servers = object.entry("mcpServers").or_insert_with(|| json!({}));
    let servers = servers.as_object_mut().context("mcpServers is not a JSON object")?;
    // Prammm used to be called Scribe: its old entry goes, whatever is asked.
    let old_scribe = servers.get("scribe").is_some_and(|old| {
        old["args"] == json!(["mcp"])
            && old["command"].as_str().is_some_and(|c| c.to_ascii_lowercase().ends_with("scribe.exe"))
    });
    if old_scribe {
        servers.remove("scribe");
    }
    match exe {
        Some(exe) => {
            let entry = json!({ "command": exe.to_string_lossy(), "args": ["mcp"] });
            if servers.get("prammm") == Some(&entry) && !old_scribe {
                return Ok(false);
            }
            servers.insert("prammm".into(), entry);
        }
        None => {
            if servers.remove("prammm").is_none() && !old_scribe {
                return Ok(false);
            }
        }
    }
    let backup = config.with_extension("json.before-prammm");
    if config.is_file() && !backup.exists() {
        std::fs::copy(config, &backup).context("cannot back up the config file")?;
    }
    if let Some(parent) = config.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let new_text = serde_json::to_string_pretty(&root)?;
    let tmp = config.with_extension("json.prammm-tmp");
    std::fs::write(&tmp, &new_text)?;
    if std::fs::rename(&tmp, config).is_err() {
        // The app may hold the file open; write it in place instead.
        let _ = std::fs::remove_file(&tmp);
        std::fs::write(config, &new_text)
            .with_context(|| format!("cannot write {}", config.display()))?;
    }
    Ok(true)
}

/// `%APPDATA%\Claude\claude_desktop_config.json`, or on macOS
/// `~/Library/Application Support/Claude/claude_desktop_config.json`.
pub fn desktop_config_path() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("Claude").join("claude_desktop_config.json"))
    } else {
        dirs::config_dir().map(|d| d.join("Claude").join("claude_desktop_config.json"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::organize::Filing;
    use crate::summarize::Summary;
    use crate::transcribe::Speaker;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("prammm-mcp-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn add_call(root: &Path, id: &str, hours_ago: i64, project: &str, title: &str, turns: &[(&str, Speaker)]) {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let started = Local::now() - Duration::hours(hours_ago);
        let meta = CallMeta {
            id: id.into(),
            started,
            ended: Some(started + Duration::minutes(30)),
            status: CallStatus::Filed,
            parts: Vec::new(),
            error: None,
            window_titles: Vec::new(),
            filing: Some(Filing {
                title: Some(title.into()),
                title_source: "calendar".into(),
                calendar: Some("teams".into()),
                organizer: Some("Kari".into()),
                project: project.into(),
                path: root.join(format!("{id}.md")),
                calendar_checked: true,
                ..Default::default()
            }),
            summary: Some(Summary {
                title: "ignored".into(),
                summary: format!("You discussed {title}."),
                actions: vec!["You: send the pricing sheet".into()],
                model: "test".into(),
                created: None,
            }),
            summary_error: None,
            title_override: None,
            folder_override: None,
        };
        meta.save(&dir).unwrap();
        let turns: Vec<Turn> = turns
            .iter()
            .enumerate()
            .map(|(i, (text, speaker))| Turn {
                speaker: *speaker,
                start: i as f64 * 10.0,
                end: i as f64 * 10.0 + 5.0,
                text: text.to_string(),
            })
            .collect();
        std::fs::write(dir.join(TURNS_FILE), serde_json::to_string(&turns).unwrap()).unwrap();
    }

    fn library(name: &str) -> (Library, PathBuf) {
        let root = temp(name);
        add_call(&root, "20261214-090000", 30, "Alpha", "Alpha roadmap", &[
            ("Good morning everyone", Speaker::Me),
            ("We need the budget numbers by Friday", Speaker::Others),
            ("I will send the budget and the pricing sheet", Speaker::Me),
        ]);
        add_call(&root, "20261215-140000", 3, "internal", "Weekly team sync", &[
            ("Short update on hiring", Speaker::Others),
        ]);
        add_call(&root, "20260101-100000", 24 * 200, "Alpha", "Old kickoff", &[("budget", Speaker::Me)]);
        (Library::new(root.clone()), root)
    }

    fn text_of(reply: &Value) -> &str {
        reply["result"]["content"][0]["text"].as_str().unwrap()
    }

    fn call(library: &Library, tool: &str, args: Value) -> Value {
        let request = json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                              "params": { "name": tool, "arguments": args } });
        handle(library, &request.to_string()).unwrap()
    }

    #[test]
    fn protocol_basics() {
        let (library, root) = library("protocol_bas");
        let init = handle(&library, r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "prammm");
        assert!(init["result"]["capabilities"]["tools"].is_object());

        let future = handle(&library, r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"2099-01-01"}}"#).unwrap();
        assert_eq!(future["result"]["protocolVersion"], DEFAULT_PROTOCOL);

        assert!(handle(&library, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
        let tools = handle(&library, r#"{"jsonrpc":"2.0","id":"a","method":"tools/list"}"#).unwrap();
        assert_eq!(tools["id"], "a");
        assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 3);

        let unknown = handle(&library, r#"{"jsonrpc":"2.0","id":3,"method":"resources/list"}"#).unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
        let bad = handle(&library, "{not json").unwrap();
        assert_eq!(bad["error"]["code"], -32700);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn serve_answers_line_by_line() {
        let (library, root) = library("serve_answer");
        let input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n";
        let mut out = Vec::new();
        serve(&library, input.as_bytes(), &mut out).unwrap();
        let lines: Vec<&str> = std::str::from_utf8(&out).unwrap().lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(serde_json::from_str::<Value>(lines[0]).unwrap()["id"], 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn list_filters_by_days_folder_and_date() {
        let (library, root) = library("list_filters");
        let reply = call(&library, "list_meetings", json!({}));
        let text = text_of(&reply);
        assert!(text.starts_with("2 meetings in the last 14 days"), "{text}");
        assert!(text.find("Weekly team sync").unwrap() < text.find("Alpha roadmap").unwrap());
        assert!(!text.contains("Old kickoff"));

        let text = text_of(&call(&library, "list_meetings", json!({ "days": "365", "folder": "alp" }))).to_string();
        assert!(text.contains("Alpha roadmap") && text.contains("Old kickoff") && !text.contains("Weekly"), "{text}");

        let day = (Local::now() - Duration::hours(3)).format("%Y-%m-%d").to_string();
        let text = text_of(&call(&library, "list_meetings", json!({ "date": day }))).to_string();
        assert!(text.contains("Weekly team sync"), "{text}");

        let reply = call(&library, "list_meetings", json!({ "date": "15.12.2026" }));
        assert_eq!(reply["result"]["isError"], true);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn search_needs_every_word_and_shows_lines() {
        let (library, root) = library("search_needs");
        let text = text_of(&call(&library, "search_meetings", json!({ "query": "Budget FRIDAY" }))).to_string();
        assert!(text.starts_with("1 meeting in the last 90 days"), "{text}");
        assert!(text.contains("[00:00:10] Others: We need the budget numbers by Friday"), "{text}");
        assert!(!text.contains("Old kickoff"));

        let text = text_of(&call(&library, "search_meetings", json!({ "query": "pricing" }))).to_string();
        assert!(text.contains("action: You: send the pricing sheet"), "{text}");

        let text = text_of(&call(&library, "search_meetings", json!({ "query": "internal hiring" }))).to_string();
        assert!(text.contains("Weekly team sync"), "{text}");

        let text = text_of(&call(&library, "search_meetings", json!({ "query": "zebra" }))).to_string();
        assert!(text.starts_with("No meeting"), "{text}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn get_returns_summary_and_pages_the_transcript() {
        let (library, root) = library("get_returns_");
        let text = text_of(&call(&library, "get_meeting", json!({ "id": "20261214-090000" }))).to_string();
        assert!(text.starts_with("# Alpha roadmap"), "{text}");
        assert!(text.contains("You discussed Alpha roadmap.") && text.contains("- You: send the pricing sheet"));
        assert!(text.contains("3 turns") && !text.contains("Good morning"), "{text}");

        let page = text_of(&call(&library, "get_meeting",
            json!({ "id": "20261214-090000", "transcript": true, "max_chars": 1000 }))).to_string();
        assert!(page.contains("(turns 1–3 of 3)") && page.contains("[00:00:00] Me: Good morning everyone"), "{page}");
        assert!(!page.contains("More:"));

        let page = text_of(&call(&library, "get_meeting",
            json!({ "id": "20261214-090000", "transcript": true, "offset": 2 }))).to_string();
        assert!(page.contains("(turns 3–3 of 3)") && !page.contains("Good morning"), "{page}");

        for id in ["..\\x", "nope", ""] {
            let reply = call(&library, "get_meeting", json!({ "id": id }));
            assert_eq!(reply["result"]["isError"], true, "{id}");
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn transcript_pages_stop_at_max_chars() {
        let root = temp("pages");
        let long = "word ".repeat(100);
        let turns: Vec<(&str, Speaker)> = (0..50).map(|_| (long.as_str(), Speaker::Others)).collect();
        add_call(&root, "20261215-100000", 1, "inbox", "Long call", &turns);
        let library = Library::new(root.clone());
        let page = text_of(&call(&library, "get_meeting",
            json!({ "id": "20261215-100000", "transcript": true, "max_chars": 2000 }))).to_string();
        assert!(page.contains("(turns 1–3 of 50)"), "{page}");
        assert!(page.contains("offset=3"), "{page}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn snippet_keeps_the_hit() {
        let text = format!("{}needle{}", "a".repeat(300), "b".repeat(300));
        let s = snippet(&text, 300, 60);
        assert!(s.contains("needle") && s.starts_with('…') && s.ends_with('…'), "{s}");
        assert_eq!(snippet("short", 0, 60), "short");
        // Folding keeps char positions, also for letters like Æ and İ.
        assert_eq!(fold("ÆØÅ İx").chars().count(), "ÆØÅ İx".chars().count());
    }

    #[test]
    fn desktop_config_keeps_other_settings() {
        let root = temp("desktop");
        let config = root.join("claude_desktop_config.json");
        std::fs::write(&config, "\u{feff}{\n  \"zeta\": 1,\n  \"mcpServers\": {},\n  \"alpha\": {\"x\": 0.1}\n}").unwrap();
        let exe = Path::new(r"C:\Programs\prammm\prammm.exe");
        assert!(set_desktop_entry(&config, Some(exe)).unwrap());
        assert!(!set_desktop_entry(&config, Some(exe)).unwrap());
        let text = std::fs::read_to_string(&config).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["mcpServers"]["prammm"]["command"], r"C:\Programs\prammm\prammm.exe");
        assert_eq!(value["mcpServers"]["prammm"]["args"][0], "mcp");
        assert_eq!(value["alpha"]["x"], 0.1);
        // Key order is kept.
        assert!(text.find("zeta").unwrap() < text.find("alpha").unwrap());
        assert!(root.join("claude_desktop_config.json.before-prammm").is_file());

        assert!(set_desktop_entry(&config, None).unwrap());
        assert!(!set_desktop_entry(&config, None).unwrap());
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        assert!(value["mcpServers"].as_object().unwrap().is_empty());

        // The entry from when Prammm was called Scribe is replaced; someone else's "scribe" stays.
        std::fs::write(&config, r#"{"mcpServers": {"scribe": {"command": "C:\\x\\scribe.exe", "args": ["mcp"]}}}"#).unwrap();
        assert!(set_desktop_entry(&config, Some(exe)).unwrap());
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        assert!(value["mcpServers"].get("scribe").is_none());
        assert!(value["mcpServers"].get("prammm").is_some());
        std::fs::write(&config, r#"{"mcpServers": {"scribe": {"command": "npx", "args": ["other"]}}}"#).unwrap();
        assert!(set_desktop_entry(&config, None).is_ok());
        let value: Value = serde_json::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        assert!(value["mcpServers"].get("scribe").is_some());

        let missing = root.join("new").join("claude_desktop_config.json");
        assert!(set_desktop_entry(&missing, Some(exe)).unwrap());
        let _ = std::fs::remove_dir_all(root);
    }
}
