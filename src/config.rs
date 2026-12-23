//! `%APPDATA%\prammm\config.toml` (macOS: `~/Library/Application Support/prammm/config.toml`):
//! where transcripts go. It holds client names, so it lives
//! outside the repo. A commented default is written on first use.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    /// Folder with one subfolder per client. A subfolder whose name appears in the meeting
    /// title receives the transcript in its `meetings` folder.
    pub clients_root: PathBuf,
    /// Transcripts that match no client and are not internal.
    pub inbox: PathBuf,
    /// Meetings organised inside your own company that match no client.
    pub internal_folder: PathBuf,
    /// Your company's Microsoft 365 tenant id(s), from the `Tid` in Teams join links.
    pub internal_tenant_ids: Vec<String>,
    /// Client folder names that are never matched (too generic).
    pub ignore_folders: Vec<String>,
    /// Folders that must never receive transcripts (for example ones shared with others).
    /// Matches go to the inbox instead.
    pub exclude: Vec<PathBuf>,
    /// Delete recordings older than this many days (transcripts are kept). 0 keeps them.
    pub retention_days: u32,
    /// Read the meeting from Outlook (the classic desktop app, when it is open).
    pub outlook_fallback: bool,
    /// Apps whose calls are recorded by themselves: Teams, Zoom, Webex, Slack. "Browsers"
    /// makes Prammm offer to record when a browser uses the mic.
    pub watch_apps: Vec<String>,
    /// Starts a recording of the mic and all audio, or stops the one running. Empty: none.
    pub record_shortcut: String,
    /// The language of the window, menu and notifications: "system", "en" or "nl".
    pub language: String,
    /// Install new versions of Prammm by itself, between calls.
    pub auto_update: bool,
    #[serde(rename = "alias")]
    pub aliases: Vec<Alias>,
    pub summary: SummaryConfig,
}

pub const DEFAULT_SHORTCUT: &str = "Ctrl+Alt+R";

/// Where the summary model runs.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum SummaryEngine {
    /// llama.cpp's server, installed with Prammm, runs `model_file` while a summary is written.
    #[default]
    Local,
    /// An OpenAI-compatible server at `url` (Ollama, LM Studio, a company endpoint).
    Server,
}

/// The summary and suggested title, written by a local model or an OpenAI-compatible server.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SummaryConfig {
    pub enabled: bool,
    pub engine: SummaryEngine,
    /// Local engine: a GGUF file in the models folder, or a full path.
    pub model_file: String,
    /// Local engine: layers to put on the GPU. Unset lets llama.cpp decide.
    pub gpu_layers: Option<u32>,
    /// Server engine: the API base, up to and including `/v1`.
    pub url: String,
    /// Server engine: the model name the server knows.
    pub model: String,
    /// Server engine: the environment variable that holds the API key, if one is needed.
    pub api_key_env: String,
    /// The language of the summary and the title: "system" (the computer's) or its name.
    pub language: String,
    /// Local engine: the context window, in tokens.
    pub num_ctx: u32,
    /// Longer transcripts are summarised in parts of this many characters first.
    pub max_chars: usize,
}

pub const DEFAULT_MODEL_FILE: &str = "Qwen3.5-4B-Q4_K_M.gguf";

impl SummaryConfig {
    /// The language to write in, by name.
    pub fn language_name(&self) -> &str {
        match self.language.trim() {
            "" | crate::lang::SYSTEM => crate::lang::system_language_name(),
            name => name,
        }
    }
}

impl Default for SummaryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            engine: SummaryEngine::Local,
            model_file: DEFAULT_MODEL_FILE.into(),
            gpu_layers: None,
            url: "http://127.0.0.1:11434/v1".into(),
            model: "qwen3.5:9b".into(),
            api_key_env: String::new(),
            language: crate::lang::SYSTEM.into(),
            num_ctx: 32_768,
            max_chars: 60_000,
        }
    }
}

/// Words in a meeting title or organizer that point to a folder.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Alias {
    #[serde(rename = "match")]
    pub words: Vec<String>,
    /// A folder name under `clients_root`, or a full path.
    pub folder: PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        let documents = dirs::document_dir().unwrap_or_else(|| PathBuf::from("."));
        Self {
            clients_root: documents.join("Clients"),
            inbox: documents.join("Meetings").join("_inbox"),
            internal_folder: documents.join("Meetings").join("Internal"),
            internal_tenant_ids: Vec::new(),
            ignore_folders: vec!["New folder".into()],
            exclude: Vec::new(),
            retention_days: 14,
            outlook_fallback: true,
            watch_apps: crate::sessions::APP_SETTINGS.iter().map(|s| s.to_string()).collect(),
            record_shortcut: DEFAULT_SHORTCUT.into(),
            language: crate::lang::SYSTEM.into(),
            auto_update: true,
            aliases: Vec::new(),
            summary: SummaryConfig::default(),
        }
    }
}

/// `%APPDATA%\prammm\config.toml`, or the file named by `PRAMMM_CONFIG` (for tests).
pub fn config_path() -> PathBuf {
    if let Some(path) = std::env::var_os("PRAMMM_CONFIG") {
        return PathBuf::from(path);
    }
    crate::paths::app_dir(&dirs::config_dir().unwrap_or_else(|| PathBuf::from("."))).join("config.toml")
}

impl Config {
    /// Loads the config, writing the commented default first if there is none.
    pub fn load_or_create() -> Result<Self> {
        let path = config_path();
        if !path.is_file() {
            std::fs::create_dir_all(path.parent().expect("config dir"))?;
            std::fs::write(&path, to_text(&Config::default()))?;
        }
        Self::load(&path)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("{} is not valid", path.display()))
    }

    /// Writes the settings to `config.toml`, with the comments that explain each one. The
    /// file is replaced in one step, so the service never reads half of it.
    pub fn save(&self) -> Result<()> {
        let path = config_path();
        std::fs::create_dir_all(path.parent().expect("config dir"))?;
        let temp = path.with_extension("toml.tmp");
        std::fs::write(&temp, to_text(self))
            .with_context(|| format!("cannot write {}", temp.display()))?;
        std::fs::rename(&temp, &path)
            .with_context(|| format!("cannot replace {}", path.display()))
    }

    /// The folder an alias points to.
    pub fn alias_folder(&self, alias: &Alias) -> PathBuf {
        if alias.folder.is_absolute() {
            alias.folder.clone()
        } else {
            self.clients_root.join(&alias.folder)
        }
    }

    pub fn is_excluded(&self, folder: &Path) -> bool {
        let folder = folder.to_string_lossy().to_lowercase();
        self.exclude
            .iter()
            .any(|e| folder.starts_with(&e.to_string_lossy().to_lowercase()))
    }
}

/// The settings as a commented `config.toml`. Used for the first default and for every save
/// from the settings screen, so the file stays readable and editable by hand.
pub fn to_text(config: &Config) -> String {
    fn value(v: impl Serialize) -> String {
        toml::Value::try_from(v).map(|v| v.to_string()).unwrap_or_else(|_| "\"\"".into())
    }
    fn path(p: &Path) -> String {
        value(p.to_string_lossy())
    }
    let mut aliases = String::new();
    for alias in &config.aliases {
        aliases.push_str(&format!(
            "\n[[alias]]\nmatch = {}\nfolder = {}\n",
            value(&alias.words),
            path(&alias.folder)
        ));
    }
    if aliases.is_empty() {
        aliases.push_str(
            "# [[alias]]\n# match = [\"short name\", \"other name\"]\n# folder = \"Client folder\"      # under clients_root, or a full path\n",
        );
    }
    let s = &config.summary;
    let engine = match s.engine {
        SummaryEngine::Local => "local",
        SummaryEngine::Server => "server",
    };
    let gpu_layers = match s.gpu_layers {
        Some(n) => format!("gpu_layers = {n}"),
        None => "# gpu_layers = 99".into(),
    };
    format!(
        r#"# Prammm settings. Change them in the Prammm window (Settings) or here.
# Changes apply to the next call (or run `prammm refile <call id>`).

# One subfolder per client. A subfolder whose name appears in the meeting title
# receives the transcript in its "meetings" folder. A folder inside Dropbox, OneDrive or
# Google Drive is uploaded by that app.
clients_root = {clients}

# Transcripts that match no client and are not internal.
inbox = {inbox}

# Meetings organised inside your company that match no client.
internal_folder = {internal}

# Your company's Microsoft 365 tenant id(s): the "Tid" in a Teams join link.
internal_tenant_ids = {tenants}

# Client folder names that are never matched (too generic).
ignore_folders = {ignore}

# Folders that must never receive transcripts, for example folders shared with others.
exclude = {exclude}

# Delete recordings older than this many days. Transcripts are kept. 0 keeps recordings.
retention_days = {retention}

# Read the meeting title and organizer from Outlook (classic Outlook, only when it is open).
outlook_fallback = {outlook}

# Calls in these apps are recorded by themselves: "Teams", "Zoom", "Webex", "Slack".
# "Browsers" (Chrome, Edge, Firefox, Safari...): Prammm offers to record when a browser
# uses the mic for a while, since browsers also use it for other things.
watch_apps = {watch_apps}

# Starts a recording of the mic and all audio (Record now), or stops the one running.
# For example "Ctrl+Alt+R", "Ctrl+Shift+F9" or on a Mac "Cmd+Shift+R". "" turns it off.
record_shortcut = {shortcut}

# The language of the window, menu and notifications: "en", "nl" or "system" (the computer's).
language = {app_language}

# Prammm looks on GitHub for a new version of itself and installs it, never during a call.
auto_update = {auto_update}

# Words in a meeting title or organizer that point to a folder that the title doesn't name.
{aliases}
# A short summary and a suggested title. The suggested title is used only when the calendar
# has none; it never picks the folder.
# engine = "local": Prammm runs llama.cpp on this PC with model_file (in the models folder)
#   while it writes a summary. Nothing leaves the PC.
# engine = "server": an OpenAI-compatible server at url, with model. For Ollama use
#   url = "http://127.0.0.1:11434/v1" and give it a context of 32K (OLLAMA_CONTEXT_LENGTH).
#   Set api_key_env to the name of an environment variable when the server needs a key.
[summary]
enabled = {enabled}
engine = "{engine}"
# "system" is the language of this computer; otherwise the name of a language, such as "Dutch".
language = {language}
model_file = {model_file}
{gpu_layers}
num_ctx = {num_ctx}
max_chars = {max_chars}
url = {url}
model = {model}
api_key_env = {api_key_env}
"#,
        clients = path(&config.clients_root),
        inbox = path(&config.inbox),
        internal = path(&config.internal_folder),
        tenants = value(&config.internal_tenant_ids),
        ignore = value(&config.ignore_folders),
        exclude = value(config.exclude.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>()),
        retention = config.retention_days,
        outlook = config.outlook_fallback,
        watch_apps = value(&config.watch_apps),
        shortcut = value(&config.record_shortcut),
        app_language = value(&config.language),
        auto_update = config.auto_update,
        enabled = s.enabled,
        language = value(&s.language),
        model_file = value(&s.model_file),
        num_ctx = s.num_ctx,
        max_chars = s.max_chars,
        url = value(&s.url),
        model = value(&s.model),
        api_key_env = value(&s.api_key_env),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_text_parses_back() {
        let config = Config::default();
        let parsed: Config = toml::from_str(&to_text(&config)).unwrap();
        assert_eq!(parsed.clients_root, config.clients_root);
        assert_eq!(parsed.retention_days, 14);
        assert!(parsed.aliases.is_empty());
        assert_eq!(parsed.summary, SummaryConfig::default());
        assert!(parsed.outlook_fallback);
        assert_eq!(parsed.watch_apps, config.watch_apps);
        assert_eq!(parsed.record_shortcut, DEFAULT_SHORTCUT);
    }

    #[test]
    fn an_old_config_watches_every_app() {
        let parsed: Config = toml::from_str("retention_days = 7\n").unwrap();
        assert!(parsed.watch_apps.iter().any(|a| a == "Zoom"));
        assert_eq!(parsed.record_shortcut, DEFAULT_SHORTCUT);
        assert!(parsed.auto_update);
    }

    #[test]
    fn a_full_config_survives_a_save() {
        let config = Config {
            clients_root: PathBuf::from(r"C:\Users\me\Dropbox\Clients"),
            inbox: PathBuf::from(r"C:\Users\me\Dropbox\Meetings\_inbox"),
            internal_tenant_ids: vec!["abc".into(), "def".into()],
            exclude: vec![PathBuf::from(r"C:\Shared 'quoted' folder")],
            retention_days: 0,
            outlook_fallback: false,
            watch_apps: vec!["Teams".into()],
            record_shortcut: String::new(),
            language: "nl".into(),
            auto_update: false,
            aliases: vec![
                Alias { words: vec!["ab".into(), "a b".into()], folder: "Alpha Beta".into() },
                Alias { words: vec!["z".into()], folder: PathBuf::from(r"D:\Zeta") },
            ],
            summary: SummaryConfig {
                engine: SummaryEngine::Server,
                gpu_layers: Some(20),
                api_key_env: "KEY".into(),
                language: "Norsk".into(),
                ..SummaryConfig::default()
            },
            ..Config::default()
        };
        let parsed: Config = toml::from_str(&to_text(&config)).unwrap();
        assert_eq!(parsed, config);
    }

    #[test]
    fn aliases_parse() {
        let parsed: Config = toml::from_str(
            "[[alias]]\nmatch = [\"ab\"]\nfolder = \"Alpha Beta\"\n",
        )
        .unwrap();
        assert_eq!(parsed.aliases[0].words, vec!["ab"]);
        assert_eq!(parsed.alias_folder(&parsed.aliases[0]), parsed.clients_root.join("Alpha Beta"));
    }

    #[test]
    fn an_old_config_gets_the_summary_defaults() {
        let parsed: Config = toml::from_str("retention_days = 7\n[summary]\nmodel = \"x\"\n").unwrap();
        assert_eq!(parsed.summary.model, "x");
        assert!(parsed.summary.enabled);
        assert_eq!(parsed.summary.language, "system");
    }

    #[test]
    fn an_ollama_config_moves_to_the_local_engine() {
        let parsed: Config = toml::from_str(
            "[summary]\nollama_url = \"http://127.0.0.1:11434\"\nmodel = \"qwen3.5:9b\"\n",
        )
        .unwrap();
        assert_eq!(parsed.summary.engine, SummaryEngine::Local);
        assert_eq!(parsed.summary.model_file, DEFAULT_MODEL_FILE);
    }

    #[test]
    fn a_server_engine_parses() {
        let parsed: Config =
            toml::from_str("[summary]\nengine = \"server\"\nurl = \"http://x/v1\"\n").unwrap();
        assert_eq!(parsed.summary.engine, SummaryEngine::Server);
        assert_eq!(parsed.summary.url, "http://x/v1");
    }
}
