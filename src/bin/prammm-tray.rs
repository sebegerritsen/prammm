//! Prammm tray app: starts at logon, records calls by itself, and records on demand with
//! Record now or its keyboard shortcut.
#![windows_subsystem = "windows"]

use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use log::{error, info, warn};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

use prammm::service::{self, Command, Status};
use prammm::config::Config;
use prammm::recorder::CallMeta;
use prammm::{lang, logging, paths, platform, shortcut, tr, update};

#[cfg(target_os = "macos")]
#[path = "../tray/macos.rs"]
mod os;
#[cfg(windows)]
#[path = "../tray/windows.rs"]
mod os;

/// How often a waiting update asks whether it suits now.
const UPDATE_RETRY: Duration = Duration::from_secs(20);

fn main() {
    if let Err(e) = logging::init() {
        eprintln!("cannot open the log: {e:#}");
    }
    if let Err(e) = start() {
        error!("tray stopped: {e:#}");
    }
}

fn start() -> Result<()> {
    // One instance only: a second start just exits.
    let Some(instance) = os::single_instance()? else {
        info!("already running; exiting");
        return Ok(());
    };
    // It comes back when it made way for an update. By then the icon and the shortcut are gone,
    // so they are free for the new version.
    let Some(ready) = run()? else {
        return Ok(());
    };
    if let Err(e) = ready.install() {
        error!("update: {e:#}");
    }
    // The new version, or this one again when the update failed.
    drop(instance);
    update::restart_tray().context("cannot start Prammm again")
}

/// The tray, until the user quits (None) or an update can be installed.
fn run() -> Result<Option<update::Ready>> {
    // macOS: a menu bar app without a Dock icon, started at login.
    os::init();

    if let Ok(config) = Config::load_or_create() {
        lang::apply(&config.language);
    }
    // `translate` below fills in the texts, again when the language changes.
    let open_app = MenuItem::new("", true, None);
    let status_item = MenuItem::new("", false, None);
    let record_now = MenuItem::new("", true, None);
    let pause = CheckMenuItem::new("", true, false, None);
    let stop = MenuItem::new("", false, None);
    let discard = MenuItem::new("", false, None);
    let open_last = MenuItem::new("", true, None);
    let open_inbox = MenuItem::new("", true, None);
    let open_settings = MenuItem::new("", true, None);
    let open_log = MenuItem::new("", true, None);
    // Windows has this in the Start menu; macOS has only the menu bar.
    let download = MenuItem::new("", true, None);
    let quit = MenuItem::new("", true, None);
    let translate = || {
        open_app.set_text(tr!("Open Prammm", "Prammm openen"));
        record_now.set_text(tr!("Record now", "Nu opnemen"));
        pause.set_text(tr!("Pause auto-recording", "Automatisch opnemen pauzeren"));
        stop.set_text(tr!("Stop and keep this recording", "Stoppen en deze opname bewaren"));
        discard.set_text(tr!("Discard this recording…", "Deze opname verwijderen…"));
        open_last.set_text(tr!("Open last transcript", "Laatste transcript openen"));
        open_inbox.set_text(tr!("Open meetings inbox", "Inbox openen"));
        open_settings.set_text(tr!("Settings", "Instellingen"));
        open_log.set_text(tr!("Open log", "Logboek openen"));
        download.set_text(tr!("Download models", "Modellen downloaden"));
        quit.set_text(tr!("Quit Prammm", "Stop Prammm"));
    };
    translate();
    status_item.set_text(status_text(&Status::Idle));
    let menu = Menu::new();
    // The three things people come for first: record, the window, its settings.
    menu.append_items(&[
        &record_now,
        &stop,
        &discard,
        &PredefinedMenuItem::separator(),
        &open_app,
        &open_settings,
        &PredefinedMenuItem::separator(),
        &status_item,
        &pause,
        &PredefinedMenuItem::separator(),
        &open_last,
        &open_inbox,
        &open_log,
    ])?;
    if os::CAN_DOWNLOAD_MODELS {
        menu.append(&download)?;
    }
    menu.append_items(&[&PredefinedMenuItem::separator(), &quit])?;
    if os::CAN_DOWNLOAD_MODELS && os::models_missing() {
        os::notify(&tr!(
            "Prammm needs its speech and summary models (about 3.4 GB); downloading them now.",
            "Prammm heeft modellen nodig voor spraak en samenvattingen (ongeveer 3,4 GB) en downloadt ze nu."
        ));
        os::download_models();
    }

    if let Some(message) = update::message_after_start() {
        os::notify(&message);
    }

    let icons = Icons::new()?;
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip(tooltip(&Status::Idle))
        .with_icon(icons.idle.clone())
        // macOS: a click on the menu bar icon shows the menu, as for every menu bar app.
        // Windows: a left click opens the window and a right click shows the menu.
        .with_menu_on_left_click(cfg!(target_os = "macos"))
        .build()
        .context("cannot create the tray icon")?;

    let (command_tx, command_rx) = mpsc::channel();
    let (status_tx, status_rx) = mpsc::channel();
    let service = std::thread::Builder::new()
        .name("service".into())
        .spawn(move || {
            let notify: service::Notify = Box::new(|message: &str| os::notify(message));
            if let Err(e) = service::run(command_rx, status_tx, notify) {
                error!("service stopped: {e:#}");
            }
        })?;

    let (update_tx, update_rx) = mpsc::channel();
    std::thread::Builder::new().name("update".into()).spawn(move || update::watch(update_tx))?;
    let mut update = None;
    let mut update_asked = Instant::now();

    // The shortcut is registered on this thread, whose message loop receives it.
    let mut hotkey = Shortcut::new();
    hotkey.apply(&record_now);
    let mut recording = false;
    let mut last_status = Status::Idle;
    let mut language = lang::current();

    let menu_events = MenuEvent::receiver();
    let tray_events = TrayIconEvent::receiver();
    let hotkey_events = GlobalHotKeyEvent::receiver();
    loop {
        os::pump_messages();

        while let Ok(event) = hotkey_events.try_recv() {
            if event.state() == HotKeyState::Pressed && hotkey.is(event.id()) {
                let command = if recording { Command::StopCurrent } else { Command::RecordNow };
                let _ = command_tx.send(command);
            }
        }
        hotkey.apply(&record_now);
        if lang::current() != language {
            language = lang::current();
            translate();
            hotkey.show(&record_now);
            status_item.set_text(status_text(&last_status));
            let _ = tray.set_tooltip(Some(tooltip(&last_status)));
        }

        while let Ok(event) = tray_events.try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
                && !cfg!(target_os = "macos")
            {
                open_ui(&[]);
            }
        }

        while let Ok(event) = menu_events.try_recv() {
            let id = event.id;
            if id == *open_app.id() {
                open_ui(&[]);
            } else if id == *pause.id() {
                let command = if pause.is_checked() {
                    Command::Pause
                } else {
                    Command::Resume
                };
                let _ = command_tx.send(command);
            } else if id == *record_now.id() {
                let _ = command_tx.send(Command::RecordNow);
            } else if id == *stop.id() {
                let _ = command_tx.send(Command::StopCurrent);
            } else if id == *discard.id() {
                if os::confirm(&tr!(
                    "Delete the recording of this call? This can't be undone.",
                    "De opname van dit gesprek verwijderen? Dit kan niet ongedaan worden gemaakt."
                )) {
                    let _ = command_tx.send(Command::DiscardCurrent);
                }
            } else if id == *open_last.id() {
                match last_transcript() {
                    Some(path) => platform::open(&path),
                    None => os::notify(&tr!("No transcripts yet", "Nog geen transcripten")),
                }
            } else if id == *open_inbox.id() {
                let dir = Config::load_or_create()
                    .map(|c| c.inbox)
                    .unwrap_or_else(|_| paths::audio_dir());
                let _ = std::fs::create_dir_all(&dir);
                platform::open(&dir);
            } else if id == *open_settings.id() {
                open_ui(&["--settings"]);
            } else if id == *open_log.id() {
                let _ = platform::edit_text(&logging::log_path());
            } else if id == *download.id() {
                os::download_models();
            } else if id == *quit.id() {
                // The meetings window is its own program: ask it to close as well.
                let _ = std::fs::write(paths::ui_quit_flag(), b"");
                let _ = command_tx.send(Command::Quit);
                let _ = service.join();
                return Ok(None);
            }
        }

        while let Ok(status) = status_rx.try_recv() {
            let icon = match &status {
                Status::Idle => &icons.idle,
                Status::Paused => &icons.paused,
                Status::Transcribing | Status::Summarizing => &icons.transcribing,
                Status::Recording { .. } => &icons.recording,
            };
            recording = matches!(status, Status::Recording { .. });
            record_now.set_enabled(!recording);
            let _ = tray.set_icon(Some(icon.clone()));
            let _ = tray.set_tooltip(Some(tooltip(&status)));
            status_item.set_text(status_text(&status));
            stop.set_enabled(recording);
            discard.set_enabled(recording);
            pause.set_checked(status == Status::Paused);
            last_status = status;
        }

        if let Ok(ready) = update_rx.try_recv() {
            update = Some(ready);
        }
        // An update waits until nothing is going on and the window is closed. The service has
        // the last word: it only stops when there is no call.
        if update.is_some() && last_status == Status::Idle && update_asked.elapsed() >= UPDATE_RETRY {
            update_asked = Instant::now();
            if !os::window_open()
                && !os::downloading_models()
                && Config::load_or_create().is_ok_and(|c| c.auto_update)
            {
                let _ = command_tx.send(Command::QuitForUpdate);
            }
        }
        if service.is_finished() {
            if update.is_none() {
                error!("the service thread ended unexpectedly");
            }
            return Ok(update);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// What Prammm is doing, for the menu.
fn status_text(status: &Status) -> String {
    match status {
        Status::Idle => tr!("Watching for calls", "Wacht op gesprekken"),
        Status::Paused => tr!("Auto-recording paused", "Automatisch opnemen gepauzeerd"),
        Status::Transcribing => tr!("Transcribing the last call", "Schrijft het laatste gesprek uit"),
        Status::Summarizing => tr!("Summarising a call", "Vat een gesprek samen"),
        Status::Recording { since, what } => {
            let since = since.format("%H:%M");
            if what.is_empty() {
                tr!("Recording mic and all audio since {since}", "Neemt microfoon en alle audio op sinds {since}")
            } else {
                tr!("Recording {what} call since {since}", "Neemt {what}-gesprek op sinds {since}")
            }
        }
    }
}

/// The same for the icon's tooltip.
fn tooltip(status: &Status) -> String {
    format!("Prammm: {}", status_text(status))
}

/// The Record now shortcut from `config.toml`, registered system-wide. Settings can change it
/// while the tray runs, so the file is read again every few seconds.
struct Shortcut {
    manager: Option<GlobalHotKeyManager>,
    /// The text in `config.toml`, and the shortcut registered for it.
    text: Option<String>,
    registered: Option<HotKey>,
    checked: Option<std::time::Instant>,
}

impl Drop for Shortcut {
    fn drop(&mut self) {
        if let (Some(manager), Some(hotkey)) = (&self.manager, self.registered.take()) {
            let _ = manager.unregister(hotkey);
        }
    }
}

impl Shortcut {
    fn new() -> Self {
        let manager = GlobalHotKeyManager::new()
            .inspect_err(|e| warn!("keyboard shortcuts are not available: {e}"))
            .ok();
        Self { manager, text: None, registered: None, checked: None }
    }

    fn is(&self, id: u32) -> bool {
        self.registered.is_some_and(|h| h.id() == id)
    }

    /// "Record now (Ctrl+Alt+R)", or without the keys when no shortcut is registered.
    fn show(&self, record_now: &MenuItem) {
        let label = tr!("Record now", "Nu opnemen");
        record_now.set_text(match (&self.registered, &self.text) {
            (Some(_), Some(text)) => format!("{label} ({})", shortcut::display(text)),
            _ => label,
        });
    }

    /// Registers the shortcut in `config.toml` when it changed, and shows it next to Record now.
    fn apply(&mut self, record_now: &MenuItem) {
        if self.checked.is_some_and(|t| t.elapsed() < Duration::from_secs(3)) {
            return;
        }
        self.checked = Some(std::time::Instant::now());
        let Ok(config) = Config::load_or_create() else { return };
        lang::apply(&config.language);
        let Some(manager) = &self.manager else { return };
        let text = config.record_shortcut.trim().to_string();
        if self.text.as_deref() == Some(text.as_str()) {
            return;
        }
        if let Some(old) = self.registered.take() {
            let _ = manager.unregister(old);
        }
        self.text = Some(text.clone());
        self.show(record_now);
        let hotkey = match shortcut::parse(&text) {
            Ok(Some(hotkey)) => hotkey,
            Ok(None) => return,
            Err(e) => {
                warn!("record_shortcut: {e}");
                os::notify(&tr!("The Record now shortcut is not valid: {e}", "De sneltoets voor Nu opnemen klopt niet: {e}"));
                return;
            }
        };
        match manager.register(hotkey) {
            Ok(()) => {
                info!("Record now shortcut: {text}");
                self.registered = Some(hotkey);
                self.show(record_now);
            }
            Err(e) => {
                warn!("cannot register the shortcut {text}: {e}");
                os::notify(&tr!(
                    "{} is taken by another app. Pick another shortcut for Record now in Settings.",
                    "{} wordt al door een andere app gebruikt. Kies bij Instellingen een andere sneltoets voor Nu opnemen.",
                    shortcut::display(&text)
                ));
            }
        }
    }
}

/// Starts the Prammm window (prammm-ui next to this program); it brings itself to the front
/// when it is already open.
fn open_ui(args: &[&str]) {
    let exe = platform::sibling_exe("prammm-ui");
    if let Err(e) = std::process::Command::new(&exe).args(args).spawn() {
        error!("cannot open {}: {e}", exe.display());
    }
}

/// The transcript of the most recent filed call.
fn last_transcript() -> Option<std::path::PathBuf> {
    let mut dirs: Vec<_> = std::fs::read_dir(paths::audio_dir())
        .ok()?
        .flatten()
        .map(|e| e.path())
        .collect();
    dirs.sort();
    dirs.iter().rev().find_map(|dir| {
        let path = CallMeta::load(dir).ok()?.filing?.path;
        path.is_file().then_some(path)
    })
}

struct Icons {
    idle: Icon,
    recording: Icon,
    paused: Icon,
    transcribing: Icon,
}

impl Icons {
    fn new() -> Result<Self> {
        Ok(Self {
            idle: icon(include_bytes!("../../assets/tray-idle.png"))?,
            recording: icon(include_bytes!("../../assets/tray-recording.png"))?,
            paused: icon(include_bytes!("../../assets/tray-paused.png"))?,
            transcribing: icon(include_bytes!("../../assets/tray-busy.png"))?,
        })
    }
}

/// The "17" stamp in one state's colour (drawn by assets/make-icons.js).
fn icon(png: &[u8]) -> Result<Icon> {
    let data = eframe::icon_data::from_png_bytes(png)?;
    Ok(Icon::from_rgba(data.rgba, data.width, data.height)?)
}
