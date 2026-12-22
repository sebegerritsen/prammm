//! A short summary and a title for a call, written by the local model (llama.cpp) or an
//! OpenAI-compatible server (see `llm`). Long calls are summarised in parts first, then as a whole.

use std::time::Instant;

use anyhow::{Result, bail};
use chrono::{DateTime, Local};
use log::info;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::SummaryConfig;
use crate::llm::Llm;
use crate::transcribe::{Turn, format_time};

/// What the model wrote; stored in call.json.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Summary {
    /// Suggested title. Used only when the calendar has none.
    pub title: String,
    pub summary: String,
    #[serde(default)]
    pub actions: Vec<String>,
    pub model: String,
    pub created: Option<DateTime<Local>>,
}

/// Summarises the turns of one call.
pub fn summarize(turns: &[Turn], config: &SummaryConfig) -> Result<Summary> {
    if turns.is_empty() {
        bail!("no speech to summarise");
    }
    let started = Instant::now();
    let llm = Llm::start(config)?;
    let chunks = chunk_turns(turns, config.max_chars);
    let material = if chunks.len() == 1 {
        format!("Transcript:\n\n{}", chunks[0])
    } else {
        // Map: notes per part. Reduce: the final summary from the notes.
        let mut notes = String::new();
        for (i, chunk) in chunks.iter().enumerate() {
            let part = llm.chat(
                &system_prompt(config),
                &format!(
                    "This is part {} of {} of a meeting transcript.\n\n{chunk}\n\n\
                     Write compact notes on this part: topics, decisions, numbers, names and \
                     agreed actions with their owner. At most 12 short bullet lines.",
                    i + 1,
                    chunks.len()
                ),
                notes_schema(),
            )?;
            let text = part["notes"].as_str().unwrap_or_default().trim().to_string();
            notes.push_str(&format!("Part {}:\n{text}\n\n", i + 1));
        }
        format!("Notes on the meeting, part by part:\n\n{notes}")
    };
    let value = llm.chat(&system_prompt(config), &final_prompt(&material), summary_schema())?;
    let summary = parse_summary(&value, &llm.label)?;
    info!(
        "summary: {} part(s), {:.0} s",
        chunks.len(),
        started.elapsed().as_secs_f64()
    );
    Ok(summary)
}

fn system_prompt(config: &SummaryConfig) -> String {
    format!(
        "You summarise meeting transcripts for the person who recorded them. \
         \"Me\" is that person; \"Others\" is everyone else in the call. \
         Write to that person: call them \"you\" (\"You agreed to send the proposal\"), \
         and name the others only when the transcript makes their names clear. \
         The transcript comes from speech recognition, so names and words can be misheard: \
         don't guess at unclear names. Plain, factual sentences; no filler. {}",
        language_rule(config.language_name())
    )
}

/// The prompt is in English, so its example words need a counterpart in the other language.
fn language_rule(language: &str) -> String {
    match language.to_lowercase().as_str() {
        "english" => "Write in English.".into(),
        "dutch" | "nederlands" => "Write the title, the summary, the notes and the actions in Dutch \
            (Nederlands), whatever language the call was in. Say \"je\" to the person who recorded \
            the call, never \"u\". Actions start with \"Jij:\" or \"Anderen:\" instead of \
            \"You:\" or \"Others:\". Keep the English words that Dutch colleagues use at work, \
            and names, as they were said."
            .into(),
        _ => format!(
            "Write the title, the summary, the notes and the actions in {language}, whatever \
             language the call was in, with \"You:\" and \"Others:\" translated as well."
        ),
    }
}

fn final_prompt(material: &str) -> String {
    format!(
        "{material}\n\n\
         Return:\n\
         - title: what the meeting was about, at most 8 words, sentence case, no date.\n\
         - summary: 3 to 5 sentences: the purpose, what was discussed and what was decided. \
         Write it to the person who recorded the call and call them \"you\"; never write \
         \"the caller\", \"the user\", \"the speaker\" or \"Me\".\n\
         - actions: agreed next steps, each starting with its owner when it was said \
         (\"You: send the proposal\", \"Others: book the room\"). An empty list when there \
         are none. At most 8."
    )
}

fn summary_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "title": { "type": "string" },
            "summary": { "type": "string" },
            "actions": { "type": "array", "items": { "type": "string" } }
        },
        "required": ["title", "summary", "actions"]
    })
}

fn notes_schema() -> Value {
    json!({
        "type": "object",
        "properties": { "notes": { "type": "string" } },
        "required": ["notes"]
    })
}

pub fn parse_summary(value: &Value, model: &str) -> Result<Summary> {
    let title = value["title"].as_str().unwrap_or_default();
    let summary = value["summary"].as_str().unwrap_or_default().trim().to_string();
    if summary.is_empty() {
        bail!("the model returned no summary");
    }
    let actions = value["actions"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|a| a.as_str())
                .map(|a| a.trim().trim_start_matches(['-', '*', '•']).trim().to_string())
                .filter(|a| !a.is_empty())
                .take(8)
                .collect()
        })
        .unwrap_or_default();
    Ok(Summary {
        title: clean_title(title),
        summary,
        actions,
        model: model.to_string(),
        created: Some(Local::now()),
    })
}

/// One line, no quotes or trailing full stop, at most about 80 characters.
pub fn clean_title(title: &str) -> String {
    let line = title.lines().next().unwrap_or_default();
    let mut title = line
        .trim()
        .trim_matches(|c: char| c == '"' || c == '\'' || c == '*' || c == '#')
        .trim()
        .trim_end_matches('.')
        .to_string();
    if title.chars().count() > 80 {
        title = title.chars().take(80).collect::<String>();
        if let Some(cut) = title.rfind(' ') {
            title.truncate(cut);
        }
    }
    title
}

/// The transcript as text lines, cut at turn boundaries into chunks of at most `max_chars`.
pub fn chunk_turns(turns: &[Turn], max_chars: usize) -> Vec<String> {
    let max_chars = max_chars.max(2_000);
    let mut chunks = vec![String::new()];
    for turn in turns {
        let line = format!(
            "[{}] {}: {}\n",
            format_time(turn.start),
            turn.speaker.label(),
            turn.text.trim()
        );
        let current = chunks.last_mut().expect("one chunk");
        if !current.is_empty() && current.len() + line.len() > max_chars {
            chunks.push(line);
        } else {
            current.push_str(&line);
        }
    }
    // A short tail adds a model call for little; fold it into the part before.
    if chunks.len() > 1 && chunks.last().is_some_and(|c| c.len() < max_chars / 4) {
        let tail = chunks.pop().expect("tail");
        chunks.last_mut().expect("chunk").push_str(&tail);
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcribe::Speaker;

    fn turns(n: usize, len: usize) -> Vec<Turn> {
        (0..n)
            .map(|i| Turn {
                speaker: if i % 2 == 0 { Speaker::Me } else { Speaker::Others },
                start: i as f64 * 10.0,
                end: i as f64 * 10.0 + 9.0,
                text: "x".repeat(len),
            })
            .collect()
    }

    #[test]
    fn short_transcript_is_one_chunk() {
        let chunks = chunk_turns(&turns(5, 100), 40_000);
        assert_eq!(chunks.len(), 1);
        assert!(chunks[0].starts_with("[00:00:00] Me: x"));
        assert!(chunks[0].contains("[00:00:10] Others: x"));
    }

    #[test]
    fn long_transcript_is_cut_at_turns() {
        // 100 turns of ~1 kB, 10 kB per chunk.
        let chunks = chunk_turns(&turns(100, 1_000), 10_000);
        assert!(chunks.len() >= 10 && chunks.len() <= 12, "{}", chunks.len());
        assert!(chunks.iter().all(|c| c.len() <= 10_000 + 1_100));
        assert!(chunks.iter().all(|c| c.starts_with('[')));
    }

    #[test]
    fn a_short_tail_joins_the_last_chunk() {
        let mut t = turns(10, 1_000);
        t.push(Turn { speaker: Speaker::Me, start: 200.0, end: 201.0, text: "bye".into() });
        let chunks = chunk_turns(&t, 5_000);
        assert!(chunks.last().unwrap().ends_with("Me: bye\n"));
        assert!(chunks.last().unwrap().len() > 1_000);
    }

    #[test]
    fn the_prompt_names_the_language() {
        let prompt = |language: &str| {
            system_prompt(&SummaryConfig { language: language.into(), ..SummaryConfig::default() })
        };
        assert!(prompt("English").ends_with("Write in English."));
        assert!(prompt("Dutch").contains("\"Jij:\" or \"Anderen:\""));
        assert!(prompt("Nederlands").contains("in Dutch"));
        assert!(prompt("Norsk").contains("actions in Norsk"));
    }

    #[test]
    fn titles_are_cleaned() {
        assert_eq!(clean_title("\"Budget review with finance.\"\nmore"), "Budget review with finance");
        assert_eq!(clean_title("## Kick-off"), "Kick-off");
        let long = "word ".repeat(30);
        assert!(clean_title(&long).len() <= 80);
    }

    #[test]
    fn summary_is_parsed() {
        let value = json!({
            "title": "Roadmap check",
            "summary": " We agreed the plan. ",
            "actions": ["- Me: send the deck", "", "Others: book a room"]
        });
        let s = parse_summary(&value, "m").unwrap();
        assert_eq!(s.title, "Roadmap check");
        assert_eq!(s.summary, "We agreed the plan.");
        assert_eq!(s.actions, vec!["Me: send the deck", "Others: book a room"]);
        assert!(parse_summary(&json!({ "title": "x", "summary": "" }), "m").is_err());
    }
}
