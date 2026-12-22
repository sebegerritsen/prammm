//! The keyboard shortcut for Record now, as written in `config.toml` ("Ctrl+Alt+R").

use std::str::FromStr;

use global_hotkey::hotkey::HotKey;

use crate::tr;

/// The shortcut, or None when the text is empty (no shortcut).
pub fn parse(text: &str) -> Result<Option<HotKey>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let hotkey = HotKey::from_str(text).map_err(|e| tr!("\"{text}\" is not a shortcut ({e})", "\"{text}\" is geen sneltoets ({e})"))?;
    if hotkey.mods.is_empty() {
        return Err(tr!(
            "\"{text}\" needs Ctrl, Alt, Shift or Cmd, or it would take the key from every app",
            "\"{text}\" heeft Ctrl, Alt, Shift of Cmd nodig, anders werkt die toets in geen enkele app meer"
        ));
    }
    Ok(Some(hotkey))
}

/// The shortcut with the key names of the user's OS: "Ctrl+Alt+R" on Windows,
/// "Control+Option+R" on a Mac. Words, not ⌃⌥⇧: the window's font has no such symbols.
pub fn display(text: &str) -> String {
    let parts: Vec<String> = text
        .split('+')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|part| name(part, cfg!(target_os = "macos")))
        .collect();
    parts.join("+")
}

fn name(part: &str, mac: bool) -> String {
    let upper = part.to_ascii_uppercase();
    let (mac_name, win_name) = match upper.as_str() {
        "CTRL" | "CONTROL" => ("Control", "Ctrl"),
        "ALT" | "OPTION" => ("Option", "Alt"),
        "SHIFT" => ("Shift", "Shift"),
        "CMD" | "COMMAND" | "SUPER" | "META" => ("Cmd", "Win"),
        "CMDORCTRL" | "COMMANDORCONTROL" | "COMMANDORCTRL" | "CMDORCONTROL" => ("Cmd", "Ctrl"),
        _ => {
            // "KeyR" and "Digit5" are written as "R" and "5".
            let key = upper.strip_prefix("KEY").or_else(|| upper.strip_prefix("DIGIT"));
            return match key {
                Some(k) if k.len() == 1 => k.to_string(),
                _ if part.len() == 1 => upper,
                _ => part.to_string(),
            };
        }
    };
    (if mac { mac_name } else { win_name }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        assert!(parse("Ctrl+Alt+R").unwrap().is_some());
        assert!(parse("cmd+shift+F9").unwrap().is_some());
        assert!(parse("  ").unwrap().is_none());
        assert!(parse("R").is_err());
        assert!(parse("Ctrl+Nope").is_err());
    }

    #[test]
    fn names() {
        assert_eq!(name("ctrl", false), "Ctrl");
        assert_eq!(name("Option", true), "Option");
        assert_eq!(name("ctrl", true), "Control");
        assert_eq!(name("KeyR", false), "R");
        assert_eq!(name("r", false), "R");
        assert_eq!(name("F9", false), "F9");
    }
}
