//! The language of the window, the menu and the notifications: English or Dutch. It follows
//! the computer unless `language` in `config.toml` says otherwise.
//!
//! Text the user sees is written as `tr!("English", "Nederlands")`. The log, the command line
//! and technical errors stay in English.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use chrono::{Datelike, NaiveDate};

/// `language` in the settings, and the summary's language: the same as the computer's.
pub const SYSTEM: &str = "system";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    English,
    Dutch,
}

const UNSET: u8 = 0;
const ENGLISH: u8 = 1;
const DUTCH: u8 = 2;

static CURRENT: AtomicU8 = AtomicU8::new(UNSET);

/// Uses the language in the settings: "system", "en" or "nl".
pub fn apply(setting: &str) {
    let language = match resolve(setting, system_tag()) {
        Language::English => ENGLISH,
        Language::Dutch => DUTCH,
    };
    CURRENT.store(language, Ordering::Relaxed);
}

pub fn current() -> Language {
    match CURRENT.load(Ordering::Relaxed) {
        ENGLISH => Language::English,
        DUTCH => Language::Dutch,
        // Tests check the English text, whatever computer they run on.
        _ if cfg!(test) => Language::English,
        _ => resolve(SYSTEM, system_tag()),
    }
}

pub fn is_dutch() -> bool {
    current() == Language::Dutch
}

/// Text in the user's language, with `format!` arguments: `tr!("{n} calls", "{n} gesprekken")`.
#[macro_export]
macro_rules! tr {
    ($english:literal, $dutch:literal $(, $($arg:tt)*)?) => {
        if $crate::lang::is_dutch() {
            format!($dutch $(, $($arg)*)?)
        } else {
            format!($english $(, $($arg)*)?)
        }
    };
}

fn resolve(setting: &str, system: &str) -> Language {
    let tag = match setting.trim() {
        "" | SYSTEM => system,
        other => other,
    };
    if primary(tag) == "nl" { Language::Dutch } else { Language::English }
}

/// The computer's first language, such as "nl-NL". Read once.
fn system_tag() -> &'static str {
    static TAG: OnceLock<String> = OnceLock::new();
    TAG.get_or_init(|| sys_locale::get_locale().unwrap_or_else(|| "en".into()))
}

/// "nl" in "nl-NL" or "nl_NL.UTF-8".
fn primary(tag: &str) -> String {
    tag.split(['-', '_', '.']).next().unwrap_or_default().to_ascii_lowercase()
}

/// The computer's language by its English name, for the summary model. English when it is one
/// that isn't listed; Settings takes any other language by name.
pub fn system_language_name() -> &'static str {
    language_name(system_tag())
}

fn language_name(tag: &str) -> &'static str {
    match primary(tag).as_str() {
        "nl" => "Dutch",
        "nb" | "nn" | "no" => "Norwegian",
        "da" => "Danish",
        "sv" => "Swedish",
        "fi" => "Finnish",
        "de" => "German",
        "fr" => "French",
        "es" => "Spanish",
        "it" => "Italian",
        "pt" => "Portuguese",
        "pl" => "Polish",
        _ => "English",
    }
}

/// "Monday 21 December", or "Maandag 21 december", to start a line with.
pub fn day_and_month(date: NaiveDate) -> String {
    if is_dutch() { dutch_day_and_month(date) } else { date.format("%A %-d %B").to_string() }
}

fn dutch_day_and_month(date: NaiveDate) -> String {
    const DAYS: [&str; 7] = ["Maandag", "Dinsdag", "Woensdag", "Donderdag", "Vrijdag", "Zaterdag", "Zondag"];
    const MONTHS: [&str; 12] = [
        "januari", "februari", "maart", "april", "mei", "juni", "juli", "augustus", "september",
        "oktober", "november", "december",
    ];
    format!(
        "{} {} {}",
        DAYS[date.weekday().num_days_from_monday() as usize],
        date.day(),
        MONTHS[date.month0() as usize]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_computer_unless_set() {
        assert_eq!(resolve("system", "nl-NL"), Language::Dutch);
        assert_eq!(resolve("system", "nl_BE.UTF-8"), Language::Dutch);
        assert_eq!(resolve("", "nb-NO"), Language::English);
        assert_eq!(resolve("en", "nl-NL"), Language::English);
        assert_eq!(resolve("nl", "en-US"), Language::Dutch);
    }

    #[test]
    fn names_the_language_for_the_model() {
        assert_eq!(language_name("nl-NL"), "Dutch");
        assert_eq!(language_name("nb-NO"), "Norwegian");
        assert_eq!(language_name("xx"), "English");
    }

    #[test]
    fn dutch_dates() {
        let date = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        assert_eq!(dutch_day_and_month(date), "Maandag 21 december");
        let sunday = NaiveDate::from_ymd_opt(2026, 3, 1).unwrap();
        assert_eq!(dutch_day_and_month(sunday), "Zondag 1 maart");
    }
}
