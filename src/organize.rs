//! Files a transcribed call: finds its calendar event, picks the client folder, writes
//! `<folder>\meetings\<date>-<time>-<title>.md` and adds a line to that folder's INDEX.md.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, FixedOffset, Local};
use log::{info, warn};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::outlook;
use crate::pipeline::{TURNS_FILE, render_turns};
use crate::recorder::CallMeta;
use crate::outlook::Meeting;
use crate::transcribe::Turn;

pub const INDEX_FILE: &str = "INDEX.md";

/// What a call was matched to; stored in call.json.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Filing {
    /// The title the transcript was filed under (see `title_source`).
    pub title: Option<String>,
    /// Where the title came from: "manual", "calendar", "ai" or "none".
    #[serde(default)]
    pub title_source: String,
    /// Which calendar answered: "teams" or "outlook".
    #[serde(default)]
    pub calendar: Option<String>,
    pub organizer: Option<String>,
    pub meeting_start: Option<String>,
    pub meeting_end: Option<String>,
    /// Client folder name, "internal" or "inbox".
    pub project: String,
    pub path: PathBuf,
    /// Overlapping events when the call could not be pinned to one.
    #[serde(default)]
    pub candidates: Vec<String>,
    /// False when the calendar could not be read; the service then tries again later.
    #[serde(default = "yes")]
    pub calendar_checked: bool,
}

fn yes() -> bool {
    true
}

/// Matches, routes and writes the transcript of the call in `dir`. Returns where it went.
pub fn file_call(dir: &Path, config: &Config) -> Result<Filing> {
    let mut meta = CallMeta::load(dir)?;
    let turns: Vec<Turn> = serde_json::from_str(
        &fs::read_to_string(dir.join(TURNS_FILE)).context("no turns.json: transcribe first")?,
    )?;
    let start = meta.started.fixed_offset();
    let end = meta
        .ended
        .unwrap_or(meta.started + Duration::seconds(turns.last().map(|t| t.end as i64).unwrap_or(0)))
        .fixed_offset();

    let (meetings, calendar) = read_calendar(&meta, start, end, config);
    let (meeting, candidates) = match_meeting(start, end, &meetings, &meta.window_titles);

    // A title typed in the UI counts as the meeting's title, for the folder too.
    let routed: Option<Meeting> = match (&meta.title_override, meeting) {
        (Some(title), Some(m)) => Some(Meeting { title: title.clone(), ..m.clone() }),
        (Some(title), None) => Some(Meeting { title: title.clone(), ..Default::default() }),
        (None, m) => m.cloned(),
    };
    let (folder, project) = match meta.folder_override.as_deref().and_then(|f| chosen_folder(config, f)) {
        Some(chosen) => chosen,
        None => route(config, routed.as_ref()),
    };
    let (name, title_source) = choose_title(&meta, meeting);

    let mut filing = Filing {
        title: Some(name.clone()),
        title_source: title_source.to_string(),
        calendar: calendar.map(str::to_string),
        organizer: meeting.and_then(|m| m.organizer.clone()),
        meeting_start: meeting.map(|m| m.start.clone()),
        meeting_end: meeting.map(|m| m.end.clone()),
        project,
        path: PathBuf::new(),
        candidates: candidates.iter().map(|m| m.title.trim().to_string()).collect(),
        calendar_checked: calendar.is_some(),
    };

    // Re-filing: take the old copy and its index line away first.
    if let Some(old) = &meta.filing {
        remove_filed(&old.path);
    }

    let dest = folder;
    fs::create_dir_all(&dest).with_context(|| format!("cannot create {}", dest.display()))?;
    let stem = format!("{}-{}", meta.started.format("%Y-%m-%d-%H%M"), slug(&name));
    let path = unique_path(&dest, &stem, "md");
    fs::write(&path, render_markdown(&meta, &filing, &name, end, dir, &turns))?;
    add_index_line(&dest, &meta, &name, end, &path)?;
    filing.path = path.clone();

    info!(
        "call {} filed ({})",
        meta.id,
        if meeting.is_some() { "calendar match" } else { "no calendar match" }
    );
    meta.filing = Some(filing.clone());
    meta.save(dir)?;
    Ok(filing)
}

/// The meetings around the call from the open Outlook app, and which calendar answered.
fn read_calendar(
    meta: &CallMeta,
    start: DateTime<FixedOffset>,
    end: DateTime<FixedOffset>,
    config: &Config,
) -> (Vec<Meeting>, Option<&'static str>) {
    if !config.outlook_fallback || !outlook::AVAILABLE {
        return (Vec::new(), None);
    }
    let from = (start - Duration::minutes(30)).to_rfc3339();
    let to = (end + Duration::minutes(30)).to_rfc3339();
    match outlook::list_meetings(&from, &to) {
        Ok(meetings) => {
            info!("call {}: calendar read from Outlook", meta.id);
            (meetings, Some("outlook"))
        }
        Err(e) => {
            warn!("call {}: Outlook calendar not available, filing without it: {e:#}", meta.id);
            (Vec::new(), None)
        }
    }
}

/// The title to file under, and where it came from: one typed in the UI, the calendar's,
/// the model's suggestion, or the time of the call.
pub fn choose_title(meta: &CallMeta, meeting: Option<&Meeting>) -> (String, &'static str) {
    let typed = meta.title_override.as_deref().map(str::trim).filter(|t| !t.is_empty());
    if let Some(title) = typed {
        return (title.to_string(), "manual");
    }
    if let Some(m) = meeting.filter(|m| !m.title.trim().is_empty()) {
        return (m.title.trim().to_string(), "calendar");
    }
    if let Some(s) = meta.summary.as_ref().filter(|s| !s.title.trim().is_empty()) {
        return (s.title.trim().to_string(), "ai");
    }
    (format!("call {}", meta.started.format("%H%M")), "none")
}

/// A folder chosen in the UI: "inbox", "internal", a client folder name or a full path.
/// An excluded folder sends the call to the inbox.
pub fn chosen_folder(config: &Config, choice: &str) -> Option<(PathBuf, String)> {
    let choice = choice.trim();
    let (folder, label) = match choice.to_lowercase().as_str() {
        "" => return None,
        "inbox" => return Some((config.inbox.clone(), "inbox".into())),
        "internal" => (config.internal_folder.clone(), "internal".to_string()),
        _ => {
            let path = PathBuf::from(choice);
            let client = if path.is_absolute() { path } else { config.clients_root.join(choice) };
            let label = client
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| choice.to_string());
            (client.join("meetings"), label)
        }
    };
    if config.is_excluded(&folder) {
        return Some((config.inbox.clone(), "inbox".into()));
    }
    Some((folder, label))
}

/// Client folder names under `clients_root`, without ignored and excluded ones, sorted.
pub fn client_folder_names(config: &Config) -> Vec<String> {
    let mut names: Vec<String> = client_folders(config)
        .into_iter()
        .filter(|name| !config.is_excluded(&config.clients_root.join(name)))
        .collect();
    names.sort_by_key(|n| n.to_lowercase());
    names
}

/// The calendar event this call belongs to, or none and the candidates when it's unclear.
pub fn match_meeting<'a>(
    start: DateTime<FixedOffset>,
    end: DateTime<FixedOffset>,
    meetings: &'a [Meeting],
    window_titles: &[String],
) -> (Option<&'a Meeting>, Vec<&'a Meeting>) {
    let mut scored: Vec<(i64, &Meeting)> = meetings
        .iter()
        .filter(|m| m.join_url.is_some() && !m.all_day)
        .filter_map(|m| {
            let m_start = DateTime::parse_from_rfc3339(&m.start).ok()?;
            let m_end = DateTime::parse_from_rfc3339(&m.end).ok()?;
            let overlap = (end.min(m_end) - start.max(m_start)).num_seconds();
            (overlap > 0).then_some((overlap, m))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    match scored.as_slice() {
        [] => (None, Vec::new()),
        [(_, only)] => (Some(*only), Vec::new()),
        [(best, first), (second, _), ..] if *best as f64 >= *second as f64 * 1.2 => {
            (Some(*first), Vec::new())
        }
        _ => {
            // Close call: the Teams meeting window's title decides.
            let windows: Vec<Vec<String>> = window_titles.iter().map(|t| tokens(t)).collect();
            let close: Vec<&Meeting> = scored
                .iter()
                .filter(|(overlap, _)| *overlap as f64 * 1.2 >= scored[0].0 as f64)
                .map(|(_, m)| *m)
                .collect();
            let named: Vec<&Meeting> = close
                .iter()
                .copied()
                .filter(|m| {
                    let title = tokens(&m.title);
                    !title.is_empty() && windows.iter().any(|w| contains_run(w, &title))
                })
                .collect();
            match named.as_slice() {
                [one] => (Some(*one), Vec::new()),
                _ => (None, close),
            }
        }
    }
}

/// The folder for a meeting: alias, then a client folder named in the title, then internal,
/// then the inbox. Returns the folder for the file and a short project label.
pub fn route(config: &Config, meeting: Option<&Meeting>) -> (PathBuf, String) {
    let inbox = (config.inbox.clone(), "inbox".to_string());
    let Some(meeting) = meeting else {
        return inbox;
    };
    let title = tokens(&meeting.title);
    let organizer = tokens(meeting.organizer.as_deref().unwrap_or(""));

    let mut chosen: Option<(PathBuf, String)> = None;
    for alias in &config.aliases {
        let hit = alias.words.iter().any(|w| {
            let w = tokens(w);
            !w.is_empty() && (contains_run(&title, &w) || contains_run(&organizer, &w))
        });
        if hit {
            let folder = config.alias_folder(alias);
            let label = folder
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            chosen = Some((folder.join("meetings"), label));
            break;
        }
    }
    if chosen.is_none() {
        chosen = client_folders(config)
            .into_iter()
            .filter(|name| {
                let name_tokens = tokens(name);
                !name_tokens.is_empty() && contains_run(&title, &name_tokens)
            })
            .max_by_key(|name| name.len())
            .map(|name| (config.clients_root.join(&name).join("meetings"), name));
    }
    // Internal: the organizer's tenant from the join link (older links only), or Outlook
    // saying the organizer is in your own organisation.
    let internal_tenant = meeting.join_url.as_deref().and_then(tenant_id).is_some_and(|tenant| {
        config
            .internal_tenant_ids
            .iter()
            .any(|t| t.eq_ignore_ascii_case(&tenant))
    });
    if chosen.is_none() && (internal_tenant || meeting.organizer_internal == Some(true)) {
        chosen = Some((config.internal_folder.clone(), "internal".to_string()));
    }
    match chosen {
        Some((folder, _)) if config.is_excluded(&folder) => inbox,
        Some(found) => found,
        None => inbox,
    }
}

fn client_folders(config: &Config) -> Vec<String> {
    let Ok(entries) = fs::read_dir(&config.clients_root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            !config
                .ignore_folders
                .iter()
                .any(|i| i.eq_ignore_ascii_case(name))
        })
        .collect()
}

/// The organizer's tenant from a Teams join link (`"Tid":"…"`, URL-encoded).
pub fn tenant_id(join_url: &str) -> Option<String> {
    let decoded = join_url
        .replace("%22", "\"")
        .replace("%3a", ":")
        .replace("%3A", ":")
        .replace("%7b", "{")
        .replace("%7B", "{");
    let after = decoded.split("\"Tid\":\"").nth(1)?;
    let id: String = after.chars().take_while(|c| *c != '"').collect();
    (id.len() >= 32).then_some(id)
}

/// Lowercase words, for matching names in titles regardless of case and punctuation.
pub fn tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

/// True when `needle` appears as consecutive words in `haystack`.
pub fn contains_run(haystack: &[String], needle: &[String]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

pub fn slug(text: &str) -> String {
    let joined = tokens(text).join("-");
    let mut slug: String = joined.chars().take(60).collect();
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() { "call".into() } else { slug }
}

fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let mut path = dir.join(format!("{stem}.{ext}"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{stem}-{n}.{ext}"));
        n += 1;
    }
    path
}

fn stem_of(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn yaml(value: &str) -> String {
    serde_json::Value::String(value.to_string()).to_string()
}

fn render_markdown(
    meta: &CallMeta,
    filing: &Filing,
    name: &str,
    end: DateTime<FixedOffset>,
    audio_dir: &Path,
    turns: &[Turn],
) -> String {
    let start = meta.started;
    let end_local = end.with_timezone(&Local);
    let mut text = String::from("---\n");
    text.push_str(&format!("title: {}\n", yaml(name)));
    text.push_str(&format!("date: {}\n", start.format("%Y-%m-%d")));
    text.push_str(&format!("start: {}\n", yaml(&start.format("%H:%M").to_string())));
    text.push_str(&format!("end: {}\n", yaml(&end_local.format("%H:%M").to_string())));
    if let Some(organizer) = &filing.organizer {
        text.push_str(&format!("organizer: {}\n", yaml(organizer)));
    }
    text.push_str(&format!("title_source: {}\n", yaml(&filing.title_source)));
    text.push_str(&format!("project: {}\n", yaml(&filing.project)));
    if !filing.candidates.is_empty() {
        let list: Vec<String> = filing.candidates.iter().map(|c| yaml(c)).collect();
        text.push_str(&format!("candidates: [{}]\n", list.join(", ")));
    }
    text.push_str("speakers: \"Me = my mic, Others = everyone else in the call\"\n");
    text.push_str("source: \"prammm, local transcription (Parakeet TDT 0.6B v3)\"\n");
    if let Some(summary) = &meta.summary {
        text.push_str(&format!(
            "summary_by: {}\n",
            yaml(&format!("{} on {}", summary.model, crate::platform::THIS_COMPUTER))
        ));
    }
    text.push_str(&format!("audio: {}\n", yaml(&audio_dir.to_string_lossy())));
    text.push_str("---\n\n");
    text.push_str(&format!(
        "# {name}\n\n{}, {}–{}\n\n",
        start.format("%A %e %B %Y"),
        start.format("%H:%M"),
        end_local.format("%H:%M")
    ));
    if let Some(summary) = &meta.summary {
        text.push_str(&format!("## Summary\n\n{}\n\n", summary.summary.trim()));
        if !summary.actions.is_empty() {
            text.push_str("**Actions**\n\n");
            for action in &summary.actions {
                text.push_str(&format!("- {action}\n"));
            }
            text.push('\n');
        }
    }
    text.push_str("## Transcript\n\n");
    if turns.is_empty() {
        text.push_str("_No speech was recognised._\n");
    } else {
        text.push_str(&render_turns(turns));
    }
    text
}

fn add_index_line(
    dest: &Path,
    meta: &CallMeta,
    name: &str,
    end: DateTime<FixedOffset>,
    path: &Path,
) -> Result<()> {
    let index = dest.join(INDEX_FILE);
    let existing = fs::read_to_string(&index).unwrap_or_else(|_| {
        "# Meetings\n\nTranscripts recorded by Prammm, newest first.\n\n".to_string()
    });
    let file = path.file_name().unwrap_or_default().to_string_lossy();
    let minutes = (end - meta.started.fixed_offset()).num_minutes().max(0);
    let line = format!(
        "- {} · [{}]({}) · {} min\n",
        meta.started.format("%Y-%m-%d %H:%M"),
        name.replace(['[', ']'], ""),
        file.replace(' ', "%20"),
        minutes
    );
    fs::write(&index, insert_newest_first(&existing, &line))?;
    Ok(())
}

/// Puts an index line before the first older one, so the list stays newest first even when
/// an old call is filed again. Lines start with "- YYYY-MM-DD HH:MM".
pub fn insert_newest_first(existing: &str, line: &str) -> String {
    let stamp = |l: &str| l.strip_prefix("- ").map(|rest| rest.chars().take(16).collect::<String>());
    let ours = stamp(line).unwrap_or_default();
    let mut out = String::with_capacity(existing.len() + line.len() + 1);
    let mut inserted = false;
    let mut in_list = false;
    for current in existing.split_inclusive('\n') {
        if let Some(theirs) = stamp(current) {
            in_list = true;
            if !inserted && theirs < ours {
                out.push_str(line);
                inserted = true;
            }
        } else if in_list && !inserted {
            // The list ended without an older line: ours goes last.
            out.push_str(line);
            inserted = true;
        }
        out.push_str(current);
    }
    if !inserted {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(line);
    }
    out
}

/// Removes a previously filed transcript, its Teams copy and its index line.
fn remove_filed(path: &Path) {
    let _ = fs::remove_file(path);
    let teams = path.with_file_name(format!("{}-teams.md", stem_of(path)));
    let _ = fs::remove_file(teams);
    let Some(dir) = path.parent() else {
        return;
    };
    let index = dir.join(INDEX_FILE);
    let file = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .replace(' ', "%20");
    if let Ok(text) = fs::read_to_string(&index) {
        let kept: String = text
            .split_inclusive('\n')
            .filter(|line| !line.contains(&format!("]({file})")))
            .collect();
        let _ = fs::write(&index, kept);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Alias;

    fn meeting(title: &str, start: &str, end: &str, tenant: &str) -> Meeting {
        Meeting {
            title: title.into(),
            start: start.into(),
            end: end.into(),
            all_day: false,
            organizer: Some("Someone".into()),
            join_url: Some(format!(
                "https://teams.microsoft.com/l/meetup-join/x/0?context=%7b%22Tid%22%3a%22{tenant}%22%2c%22Oid%22%3a%22y%22%7d"
            )),
            organizer_internal: None,
        }
    }

    fn t(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }

    const TENANT: &str = "11111111-2222-3333-4444-555555555555";

    #[test]
    fn picks_the_event_with_most_overlap() {
        let meetings = vec![
            meeting("Early", "2026-12-11T08:00:00Z", "2026-12-11T08:30:00Z", TENANT),
            meeting("Main", "2026-12-11T08:30:00Z", "2026-12-11T09:30:00Z", TENANT),
        ];
        let (m, _) = match_meeting(t("2026-12-11T08:25:00Z"), t("2026-12-11T09:20:00Z"), &meetings, &[]);
        assert_eq!(m.unwrap().title, "Main");
    }

    #[test]
    fn a_tie_is_settled_by_the_window_title() {
        let meetings = vec![
            meeting("Demo for Alpha", "2026-12-11T09:00:00Z", "2026-12-11T11:00:00Z", TENANT),
            meeting("Alpha internal prep", "2026-12-11T09:00:00Z", "2026-12-11T11:00:00Z", TENANT),
        ];
        let start = t("2026-12-11T09:00:00Z");
        let end = t("2026-12-11T10:00:00Z");
        let (m, candidates) = match_meeting(start, end, &meetings, &[]);
        assert!(m.is_none());
        assert_eq!(candidates.len(), 2);
        let titles = vec!["Demo for Alpha | Microsoft Teams".to_string()];
        let (m, _) = match_meeting(start, end, &meetings, &titles);
        assert_eq!(m.unwrap().title, "Demo for Alpha");
    }

    #[test]
    fn events_without_a_teams_link_are_ignored() {
        let mut reminder = meeting("Reminder", "2026-12-11T09:00:00Z", "2026-12-11T09:05:00Z", TENANT);
        reminder.join_url = None;
        let meetings = [reminder];
        let (m, _) = match_meeting(t("2026-12-11T09:00:00Z"), t("2026-12-11T09:30:00Z"), &meetings, &[]);
        assert!(m.is_none());
    }

    fn config_with_clients(names: &[&str]) -> (Config, PathBuf) {
        let root = std::env::temp_dir().join(format!("prammm-test-{}", std::process::id()))
            .join(names.join("_").replace(' ', ""));
        for name in names {
            fs::create_dir_all(root.join(name)).unwrap();
        }
        let config = Config {
            clients_root: root.clone(),
            inbox: root.join("_inbox"),
            internal_folder: root.join("_internal"),
            internal_tenant_ids: vec![TENANT.into()],
            ..Config::default()
        };
        (config, root)
    }

    #[test]
    fn routes_by_client_folder_alias_tenant_and_inbox() {
        let (mut config, root) = config_with_clients(&["Alpha Beta", "Gamma", "New folder"]);
        let at = |title: &str, tenant: &str| meeting(title, "2026-12-11T09:00:00Z", "2026-12-11T10:00:00Z", tenant);

        let (folder, project) = route(&config, Some(&at("Kick-off alpha beta", "x")));
        assert_eq!(project, "Alpha Beta");
        assert_eq!(folder, root.join("Alpha Beta").join("meetings"));

        // Word boundaries: "Gammaray" is not "Gamma".
        let (_, project) = route(&config, Some(&at("Gammaray review", "other-tenant-0000000000000000000000")));
        assert_eq!(project, "inbox");

        let (_, project) = route(&config, Some(&at("Weekly team sync", TENANT)));
        assert_eq!(project, "internal");

        config.aliases.push(Alias { words: vec!["AB".into()], folder: "Alpha Beta".into() });
        let (_, project) = route(&config, Some(&at("AB - recap", "x")));
        assert_eq!(project, "Alpha Beta");

        config.exclude.push(root.join("Gamma"));
        let (_, project) = route(&config, Some(&at("Gamma status", "x")));
        assert_eq!(project, "inbox");

        assert_eq!(route(&config, None).1, "inbox");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn outlook_internal_organizer_routes_to_internal() {
        let (config, root) = config_with_clients(&["Delta"]);
        let mut m = meeting("Planning", "2026-12-11T09:00:00Z", "2026-12-11T10:00:00Z", "x");
        m.join_url = Some("https://teams.microsoft.com/meet/123?p=abc".into());
        assert_eq!(route(&config, Some(&m)).1, "inbox");
        m.organizer_internal = Some(true);
        assert_eq!(route(&config, Some(&m)).1, "internal");
        // A client named in the title still wins.
        m.title = "Delta planning".into();
        assert_eq!(route(&config, Some(&m)).1, "Delta");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn folder_chosen_in_the_ui() {
        let (mut config, root) = config_with_clients(&["Echo", "Shared"]);
        assert_eq!(chosen_folder(&config, "Echo").unwrap(), (root.join("Echo").join("meetings"), "Echo".to_string()));
        assert_eq!(chosen_folder(&config, "internal").unwrap().1, "internal");
        assert_eq!(chosen_folder(&config, "Inbox").unwrap().1, "inbox");
        assert!(chosen_folder(&config, " ").is_none());
        config.exclude.push(root.join("Shared"));
        assert_eq!(chosen_folder(&config, "Shared").unwrap().1, "inbox");
        assert_eq!(client_folder_names(&config), vec!["Echo".to_string()]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn title_order_is_typed_calendar_ai_time() {
        use crate::recorder::{CallMeta, CallStatus};
        use crate::summarize::Summary;
        let mut meta = CallMeta {
            id: "x".into(),
            started: chrono::Local::now(),
            ended: None,
            status: CallStatus::Filed,
            parts: Vec::new(),
            error: None,
            window_titles: Vec::new(),
            filing: None,
            summary: None,
            summary_error: None,
            title_override: None,
            folder_override: None,
        };
        let m = meeting("Calendar title ", "2026-12-11T09:00:00Z", "2026-12-11T10:00:00Z", TENANT);
        assert_eq!(choose_title(&meta, None).1, "none");
        meta.summary = Some(Summary { title: "AI title".into(), summary: "s".into(), ..Default::default() });
        assert_eq!(choose_title(&meta, None), ("AI title".to_string(), "ai"));
        assert_eq!(choose_title(&meta, Some(&m)), ("Calendar title".to_string(), "calendar"));
        meta.title_override = Some("Typed".into());
        assert_eq!(choose_title(&meta, Some(&m)), ("Typed".to_string(), "manual"));
    }

    #[test]
    fn tenant_from_join_link() {
        let m = meeting("x", "2026-12-11T09:00:00Z", "2026-12-11T10:00:00Z", TENANT);
        assert_eq!(tenant_id(m.join_url.as_deref().unwrap()).as_deref(), Some(TENANT));
    }

    #[test]
    fn index_stays_newest_first() {
        let header = "# Meetings\n\nTranscripts recorded by Prammm, newest first.\n\n";
        let a = "- 2026-12-16 09:02 · [A](a.md) · 5 min\n";
        let b = "- 2026-12-15 10:23 · [B](b.md) · 5 min\n";
        let c = "- 2026-12-14 15:00 · [C](c.md) · 5 min\n";
        let one = insert_newest_first(header, b);
        assert_eq!(one, format!("{header}{b}"));
        let two = insert_newest_first(&one, a);
        assert_eq!(two, format!("{header}{a}{b}"));
        let three = insert_newest_first(&two, c);
        assert_eq!(three, format!("{header}{a}{b}{c}"));
        let mid = insert_newest_first(&format!("{header}{a}{c}"), b);
        assert_eq!(mid, format!("{header}{a}{b}{c}"));
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Demo & Script: v2!"), "demo-script-v2");
        assert_eq!(slug("!!!"), "call");
    }
}
