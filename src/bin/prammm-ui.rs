//! Prammm window: recorded calls with their title, folder, summary and transcript.
//! Reads the call folders on disk; changes go through `prammm refile|summarize`.
#![windows_subsystem = "windows"]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use chrono::{Local, NaiveDate};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Key, Margin, RichText, Sense, TextFormat,
    text::{LayoutJob, TextWrapping},
};
#[cfg(windows)]
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
#[cfg(windows)]
use windows::Win32::System::Threading::CreateMutexW;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SW_RESTORE, SetForegroundWindow, ShowWindow};
#[cfg(windows)]
use windows::core::{HSTRING, w};

use prammm::config::Config;
use prammm::lang;
use prammm::organize;
use prammm::paths;
use prammm::platform::{self, Background, THIS_COMPUTER};
use prammm::pipeline::TURNS_FILE;
use prammm::recorder::{CallMeta, CallStatus, META_FILE};
use prammm::tr;
use prammm::transcribe::{Speaker, Turn, format_time};

#[path = "../ui/settings.rs"]
mod settings;
#[path = "../ui/theme.rs"]
mod theme;

use theme::{bold, medium, palette, semibold};

/// In both languages: a second start finds the window by its title on Windows.
const WINDOW_TITLES: (&str, &str) = ("Prammm meetings", "Prammm gesprekken");

fn window_title() -> &'static str {
    if lang::is_dutch() { WINDOW_TITLES.1 } else { WINDOW_TITLES.0 }
}

fn main() -> eframe::Result {
    // `--settings` (the tray's Settings item) opens the settings screen.
    let open_settings = std::env::args().any(|a| a == "--settings");
    // A Quit from an earlier run must not close this window.
    let _ = std::fs::remove_file(paths::ui_quit_flag());
    if bring_running_window_forward() {
        if open_settings {
            let _ = std::fs::write(show_settings_flag(), b"");
        }
        return Ok(());
    }
    if let Ok(config) = Config::load_or_create() {
        lang::apply(&config.language);
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(window_title())
            .with_app_id("prammm")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([760.0, 480.0])
            .with_icon(Arc::new(window_icon())),
        ..Default::default()
    };
    eframe::run_native(
        window_title(),
        options,
        Box::new(move |cc| {
            let mut app = App::new(&cc.egui_ctx);
            app.view = if open_settings { View::Settings } else { View::Calls };
            Ok(Box::new(app))
        }),
    )
}

/// Left by a second `prammm-ui --settings` for the window that is already open.
fn show_settings_flag() -> PathBuf {
    paths::local_dir().join("ui-show-settings")
}

/// Left by a second start on macOS: the open window comes to the front.
fn raise_flag() -> PathBuf {
    paths::local_dir().join("ui-raise")
}

/// One window only: a second start asks the first to come to the front, and exits.
#[cfg(not(windows))]
fn bring_running_window_forward() -> bool {
    use std::sync::OnceLock;
    // The lock is held for the life of the process.
    static LOCK: OnceLock<std::fs::File> = OnceLock::new();
    let _ = std::fs::create_dir_all(paths::local_dir());
    let Ok(file) = std::fs::File::create(paths::local_dir().join("ui.lock")) else {
        return false;
    };
    if file.try_lock().is_ok() {
        let _ = LOCK.set(file);
        let _ = std::fs::remove_file(raise_flag());
        return false;
    }
    let _ = std::fs::write(raise_flag(), b"");
    true
}

/// One window only: a second start brings the first to the front and exits.
#[cfg(windows)]
fn bring_running_window_forward() -> bool {
    unsafe {
        // The handle stays open for the life of the process.
        let _ = CreateMutexW(None, false, w!("Local\\prammm-ui"));
        if GetLastError() != ERROR_ALREADY_EXISTS {
            return false;
        }
        for title in [WINDOW_TITLES.0, WINDOW_TITLES.1] {
            if let Ok(hwnd) = FindWindowW(None, &HSTRING::from(title)) {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }
    true
}

struct Row {
    dir: PathBuf,
    meta: CallMeta,
    modified: Option<SystemTime>,
}

impl Row {
    fn id(&self) -> &str {
        &self.meta.id
    }
}

struct Job {
    id: String,
    verb: &'static str,
    child: Child,
}

struct Note {
    text: String,
    error: bool,
    at: Instant,
}

#[derive(PartialEq)]
enum View {
    Calls,
    Settings,
}

struct App {
    view: View,
    settings: settings::Settings,
    rows: Vec<Row>,
    last_scan: Option<Instant>,
    config: Config,
    folders: Vec<String>,
    last_folder_scan: Option<Instant>,
    selected: Option<String>,
    search: String,
    title_edit: String,
    title_edit_id: Option<String>,
    turns: HashMap<String, (Option<SystemTime>, Arc<Vec<Turn>>)>,
    jobs: Vec<Job>,
    note: Option<Note>,
    prammm_exe: PathBuf,
    logo: egui::TextureHandle,
}

impl App {
    fn new(ctx: &egui::Context) -> Self {
        theme::setup(ctx);
        let prammm_exe = platform::sibling_exe("prammm");
        let config = Config::load_or_create().unwrap_or_default();
        let _ = std::fs::remove_file(show_settings_flag());
        let mut app = Self {
            view: View::Calls,
            settings: settings::Settings::new(&config),
            rows: Vec::new(),
            last_scan: None,
            config,
            folders: Vec::new(),
            last_folder_scan: None,
            selected: None,
            search: String::new(),
            title_edit: String::new(),
            title_edit_id: None,
            turns: HashMap::new(),
            jobs: Vec::new(),
            note: None,
            prammm_exe,
            logo: load_logo(ctx),
        };
        app.scan();
        app.selected = app.rows.first().map(|r| r.id().to_string());
        app
    }

    /// Re-reads call.json files that changed, and the settings and client folders now and then.
    fn scan(&mut self) {
        self.last_scan = Some(Instant::now());
        if std::fs::remove_file(show_settings_flag()).is_ok() {
            self.view = View::Settings;
        }
        let mut known: HashMap<PathBuf, Row> =
            self.rows.drain(..).map(|r| (r.dir.clone(), r)).collect();
        let mut rows = Vec::new();
        if let Ok(entries) = std::fs::read_dir(paths::audio_dir()) {
            for dir in entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
                let modified = std::fs::metadata(dir.join(META_FILE)).and_then(|m| m.modified()).ok();
                match known.remove(&dir) {
                    Some(row) if row.modified == modified => rows.push(row),
                    _ => {
                        if let Ok(meta) = CallMeta::load(&dir) {
                            rows.push(Row { dir, meta, modified });
                        }
                    }
                }
            }
        }
        rows.sort_by(|a, b| b.meta.started.cmp(&a.meta.started));
        self.rows = rows;

        if self.last_folder_scan.is_none_or(|t| t.elapsed() > Duration::from_secs(15)) {
            self.last_folder_scan = Some(Instant::now());
            if let Ok(config) = Config::load_or_create() {
                self.settings.refresh(&config);
                self.config = config;
            }
            self.folders = organize::client_folder_names(&self.config);
        }
    }

    fn row(&self, id: &str) -> Option<&Row> {
        self.rows.iter().find(|r| r.id() == id)
    }

    fn turns_of(&mut self, dir: &Path, id: &str) -> Arc<Vec<Turn>> {
        let path = dir.join(TURNS_FILE);
        let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        if let Some((when, turns)) = self.turns.get(id)
            && *when == modified
        {
            return turns.clone();
        }
        let turns: Vec<Turn> = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        let turns = Arc::new(turns);
        self.turns.insert(id.to_string(), (modified, turns.clone()));
        turns
    }

    fn busy(&self, id: &str) -> Option<&'static str> {
        self.jobs.iter().find(|j| j.id == id).map(|j| j.verb)
    }

    fn say(&mut self, text: impl Into<String>, error: bool) {
        self.note = Some(Note { text: text.into(), error, at: Instant::now() });
    }

    /// Runs `prammm <verb> <call folder>` in the background.
    fn run(&mut self, verb: &'static str, id: &str, dir: &Path) {
        let spawned = Command::new(&self.prammm_exe)
            .arg(verb)
            .arg(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .hidden()
            .spawn();
        match spawned {
            Ok(child) => self.jobs.push(Job { id: id.to_string(), verb, child }),
            Err(e) => self.say(tr!("Cannot start {}: {e}", "{} start niet: {e}", self.prammm_exe.display()), true),
        }
    }

    fn reap_jobs(&mut self) {
        let mut finished = Vec::new();
        self.jobs.retain_mut(|job| match job.child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                finished.push((job.verb, status.success()));
                false
            }
            Err(_) => false,
        });
        for (verb, ok) in finished {
            let what = match verb {
                "summarize" => tr!("Summary", "Samenvatting"),
                _ => tr!("Filing", "Opslaan"),
            };
            if ok {
                self.say(tr!("{what} done", "{what} klaar"), false);
            } else {
                self.say(tr!(
                    "{what} failed; see the log (Open log in Prammm's menu)",
                    "{what} mislukt; zie het logboek (Logboek openen in het Prammm-menu)"
                ), true);
            }
            self.scan();
        }
    }

    /// Changes call.json, then files the call again.
    fn change_and_refile(&mut self, id: &str, change: impl FnOnce(&mut CallMeta)) {
        let Some(dir) = self.row(id).map(|r| r.dir.clone()) else {
            return;
        };
        let result = CallMeta::load(&dir).and_then(|mut meta| {
            change(&mut meta);
            meta.save(&dir)
        });
        match result {
            Ok(()) => self.run("refile", id, &dir),
            Err(e) => self.say(tr!("Cannot save: {e:#}", "Kan niet opslaan: {e:#}"), true),
        }
        self.scan();
    }

    fn visible_ids(&mut self) -> Vec<String> {
        let terms: Vec<String> = self
            .search
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let candidates: Vec<(String, PathBuf, String)> = self
            .rows
            .iter()
            .map(|r| (r.id().to_string(), r.dir.clone(), searchable(&r.meta)))
            .collect();
        if terms.is_empty() {
            return candidates.into_iter().map(|(id, _, _)| id).collect();
        }
        candidates
            .into_iter()
            .filter(|(id, dir, text)| {
                let mut haystack = text.clone();
                if !terms.iter().all(|t| haystack.contains(t)) {
                    for turn in self.turns_of(dir, id).iter() {
                        haystack.push(' ');
                        haystack.push_str(&turn.text.to_lowercase());
                    }
                }
                terms.iter().all(|t| haystack.contains(t))
            })
            .map(|(id, _, _)| id)
            .collect()
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.reap_jobs();
        if self.last_scan.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            self.scan();
            if std::fs::remove_file(paths::ui_quit_flag()).is_ok() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
            if std::fs::remove_file(raise_flag()).is_ok() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
        if self.note.as_ref().is_some_and(|n| n.at.elapsed() > Duration::from_secs(8)) {
            self.note = None;
        }
        let ids = self.visible_ids();
        if self.view == View::Calls {
            self.keyboard(ui, &ids);
        }

        egui::Panel::left("calls")
            .default_size(340.0)
            .min_size(280.0)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(palette(ui).side).inner_margin(Margin::symmetric(14, 16)))
            .show(ui, |ui| self.list(ui, &ids));
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(palette(ui).canvas).inner_margin(Margin::symmetric(32, 24)))
            .show(ui, |ui| match self.view {
                View::Calls => self.detail(ui),
                View::Settings => {
                    if let Some(config) = self.settings.show(ui, &self.folders) {
                        lang::apply(&config.language);
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(window_title().into()));
                        self.config = config;
                        self.folders = organize::client_folder_names(&self.config);
                        self.last_folder_scan = Some(Instant::now());
                    }
                }
            });

        let wait = if self.jobs.is_empty() { 2_000 } else { 400 };
        ui.ctx().request_repaint_after(Duration::from_millis(wait));
    }
}

impl App {
    /// Up and down move through the list when no text field has focus.
    fn keyboard(&mut self, ui: &egui::Ui, ids: &[String]) {
        if ui.ctx().memory(|m| m.focused().is_some()) || ids.is_empty() {
            return;
        }
        let (down, up) = ui.input(|i| (i.key_pressed(Key::ArrowDown), i.key_pressed(Key::ArrowUp)));
        if !down && !up {
            return;
        }
        let at = self
            .selected
            .as_ref()
            .and_then(|s| ids.iter().position(|id| id == s));
        let next = match (at, down) {
            (None, _) => 0,
            (Some(i), true) => (i + 1).min(ids.len() - 1),
            (Some(i), false) => i.saturating_sub(1),
        };
        self.selected = Some(ids[next].clone());
    }

    fn list(&mut self, ui: &mut egui::Ui, ids: &[String]) {
        theme::sidebar_visuals(ui);
        ui.horizontal(|ui| {
            ui.add(egui::Image::new(&self.logo).fit_to_exact_size(egui::vec2(44.0, 44.0)));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(RichText::new(tr!("Meetings", "Gesprekken")).font(bold(20.0)));
                let calls = match self.rows.len() {
                    1 => tr!("1 call", "1 gesprek"),
                    n => tr!("{n} calls", "{n} gesprekken"),
                };
                ui.label(RichText::new(calls).small().weak());
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if self.settings.is_dirty() {
                    tr!("Settings •", "Instellingen •")
                } else {
                    tr!("Settings", "Instellingen")
                };
                let on = self.view == View::Settings;
                if ui
                    .add(egui::Button::selectable(on, label).frame_when_inactive(true))
                    .on_hover_text(tr!("Where transcripts are saved, filing and summaries", "Waar transcripten komen, mappen en samenvattingen"))
                    .clicked()
                {
                    self.view = if on { View::Calls } else { View::Settings };
                }
            });
        });
        ui.add_space(10.0);
        ui.add(
            egui::TextEdit::singleline(&mut self.search)
                .hint_text(RichText::new(tr!("Search titles and transcripts", "Zoek in titels en transcripten")).color(palette(ui).side_soft))
                .margin(Margin::symmetric(10, 7))
                .desired_width(f32::INFINITY),
        );
        ui.add_space(12.0);

        let mut clicked = None;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                let today = Local::now().date_naive();
                ui.spacing_mut().item_spacing.y = 3.0;
                let mut last_day: Option<NaiveDate> = None;
                for id in ids {
                    let Some(row) = self.row(id) else { continue };
                    let day = row.meta.started.date_naive();
                    if last_day != Some(day) {
                        last_day = Some(day);
                        ui.add_space(if ui.cursor().top() > ui.min_rect().top() + 4.0 { 10.0 } else { 0.0 });
                        ui.label(RichText::new(day_label(day, today)).font(semibold(13.0)).weak());
                        ui.add_space(2.0);
                    }
                    let selected = self.view == View::Calls && self.selected.as_deref() == Some(id.as_str());
                    let busy = self.busy(id);
                    if call_row(ui, row, selected, busy).clicked() {
                        clicked = Some(id.clone());
                    }
                }
                if ids.is_empty() {
                    ui.add_space(20.0);
                    ui.label(RichText::new(if self.search.is_empty() {
                        tr!("No calls recorded yet.", "Nog geen gesprekken opgenomen.")
                    } else {
                        tr!("Nothing matches.", "Niets gevonden.")
                    }).weak());
                }
            });
        if let Some(id) = clicked {
            self.selected = Some(id);
            self.view = View::Calls;
        }
    }

    fn detail(&mut self, ui: &mut egui::Ui) {
        let Some(id) = self.selected.clone() else {
            ui.centered_and_justified(|ui| ui.label(RichText::new(tr!("Select a call", "Kies een gesprek")).weak()));
            return;
        };
        let Some(row) = self.row(&id) else {
            self.selected = None;
            return;
        };
        let dir = row.dir.clone();
        let meta = row.meta.clone();
        let current_title = call_title(&meta);
        if self.title_edit_id.as_deref() != Some(id.as_str()) {
            self.title_edit = current_title.clone();
            self.title_edit_id = Some(id.clone());
        }
        let busy = self.busy(&id);
        let settled = matches!(meta.status, CallStatus::Filed | CallStatus::Transcribed);
        let can_change = settled && busy.is_none();

        if let Some(note) = &self.note {
            let color = if note.error { error_color(ui) } else { ok_color(ui) };
            ui.label(RichText::new(&note.text).color(color));
            ui.add_space(4.0);
        }

        // Title: editable once the call is transcribed. Enter or Save files it again.
        let mut entered = false;
        if can_change {
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.title_edit)
                    .font(bold(28.0))
                    .text_color(palette(ui).text)
                    .desired_width(f32::INFINITY)
                    .frame(egui::Frame::new().inner_margin(Margin::symmetric(0, 2)))
                    .hint_text(tr!("Title", "Titel")),
            );
            entered = response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        } else {
            ui.add_space(2.0);
            ui.add(egui::Label::new(RichText::new(&current_title).font(bold(28.0))).truncate());
        }
        let edited = self.title_edit.trim() != current_title.trim();
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(when_line(&meta)).weak());
            if let Some(source) = title_source_label(&meta) {
                ui.label(RichText::new(format!("· {source}")).weak());
            }
            if let Some(organizer) = meta.filing.as_ref().and_then(|f| f.organizer.clone()).filter(|o| !o.is_empty()) {
                ui.label(RichText::new(tr!("· organised by {organizer}", "· georganiseerd door {organizer}")).weak());
            }
        });
        let mut save_title = edited && entered;
        if edited && can_change {
            ui.horizontal(|ui| {
                if theme::primary_button(ui, &tr!("Save title", "Titel opslaan")).clicked() {
                    save_title = true;
                }
                if ui.button(tr!("Cancel", "Annuleren")).clicked() {
                    self.title_edit = current_title.clone();
                }
                ui.label(RichText::new(tr!("A typed title also picks the client folder, like a calendar title.", "Een getypte titel bepaalt ook de klantmap, net als een titel uit de agenda.")).small().weak());
            });
        }
        if save_title {
            let title = self.title_edit.trim().to_string();
            self.change_and_refile(&id, |m| m.title_override = (!title.is_empty()).then_some(title));
            self.title_edit_id = None;
        }
        ui.add_space(10.0);

        // Folder, actions.
        let mut new_folder: Option<Option<String>> = None;
        let mut action: Option<&'static str> = None;
        // Before the transcript exists there is nothing to file or open.
        if settled {
            ui.horizontal_wrapped(|ui| {
                ui.label(tr!("Folder", "Map"));
                ui.add_enabled_ui(can_change, |ui| {
                    let current = meta.folder_override.clone();
                    let selected_text = match &current {
                        None => tr!("Automatic: {}", "Automatisch: {}", project_label(&meta)),
                        Some(f) => folder_choice_label(f),
                    };
                    let mut choice = current.clone();
                    egui::ComboBox::from_id_salt(("folder", &id))
                        .selected_text(selected_text)
                        .width(200.0)
                        .height(420.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut choice, None, tr!("Automatic", "Automatisch"));
                            ui.selectable_value(&mut choice, Some("inbox".to_string()), "Inbox");
                            ui.selectable_value(&mut choice, Some("internal".to_string()), tr!("Internal", "Intern"));
                            ui.separator();
                            for name in &self.folders {
                                ui.selectable_value(&mut choice, Some(name.clone()), name);
                            }
                        });
                    if choice != current {
                        new_folder = Some(choice);
                    }
                });
                if ui
                    .add_enabled(can_change, egui::Button::new(tr!("File again", "Opnieuw opslaan")))
                    .on_hover_text(tr!("Look up the calendar again and refile", "Kijk opnieuw in de agenda en kies de map opnieuw"))
                    .clicked()
                {
                    action = Some("refile");
                }
                ui.separator();
                let file = meta.filing.as_ref().map(|f| f.path.clone()).filter(|p| p.is_file());
                if ui
                    .add_enabled(file.is_some(), egui::Button::new(tr!("Open", "Openen")))
                    .on_hover_text(tr!("Open the transcript file", "Open het transcript"))
                    .clicked()
                    && let Some(path) = &file
                {
                    platform::open(path);
                }
                if ui.add_enabled(file.is_some(), egui::Button::new(tr!("Show in folder", "Toon in map"))).clicked()
                    && let Some(path) = &file
                {
                    platform::reveal(path);
                }
                let has_turns = dir.join(TURNS_FILE).is_file();
                if ui
                    .add_enabled(can_change && has_turns && self.config.summary.enabled, egui::Button::new(tr!("Summarise again", "Samenvatten")))
                    .on_hover_text(tr!("With {} on {THIS_COMPUTER}", "Met {} op deze computer", self.config.summary.model))
                    .clicked()
                {
                    action = Some("summarize");
                }
                if let Some(verb) = busy {
                    ui.spinner();
                    ui.label(if verb == "summarize" {
                    tr!("Summarising…", "Samenvatten…")
                } else {
                    tr!("Filing…", "Opslaan…")
                });
                }
            });
        }
        if let Some(choice) = new_folder {
            self.change_and_refile(&id, |m| m.folder_override = choice);
        }
        if let Some(verb) = action {
            self.run(verb, &id, &dir);
        }

        // Problems worth knowing about.
        for problem in problems(&meta) {
            ui.add_space(6.0);
            ui.label(RichText::new(problem).color(error_color(ui)));
        }
        ui.add_space(14.0);

        let turns = self.turns_of(&dir, &id);
        let search = self.search.trim().to_lowercase();
        egui::ScrollArea::vertical()
            .id_salt(("detail", &id))
            .auto_shrink(false)
            .show(ui, |ui| {
                if meta.status == CallStatus::Failed && turns.is_empty() {
                    ui.label(tr!(
                        "This call has no transcript, because something went wrong while handling it.",
                        "Dit gesprek heeft geen transcript, omdat er iets misging bij het verwerken."
                    ));
                    return;
                }
                summary_card(ui, &meta, busy == Some("summarize"));
                ui.add_space(18.0);
                ui.label(RichText::new(tr!("Transcript · {} turns", "Transcript · {} beurten", turns.len())).font(bold(18.0)).color(palette(ui).accent));
                ui.label(RichText::new(tr!("Me is your mic; Others is everyone else in the call.", "Ik is je microfoon; Anderen is iedereen aan de andere kant.")).small().weak());
                ui.add_space(8.0);
                if turns.is_empty() {
                    ui.label(RichText::new(match meta.status {
                        CallStatus::Recording => tr!("Recording now. The transcript follows after the call.", "Wordt nu opgenomen. Het transcript volgt na het gesprek."),
                        CallStatus::Recorded | CallStatus::Transcribing => tr!("Transcribing…", "Uitschrijven…"),
                        _ => tr!("No speech was recognised.", "Er is geen spraak herkend."),
                    }).weak());
                }
                for turn in turns.iter() {
                    ui.label(turn_job(ui, turn, &search));
                    ui.add_space(6.0);
                }
            });
    }
}

/// One call in the list: time and title, then length and folder or status.
fn call_row(ui: &mut egui::Ui, row: &Row, selected: bool, busy: Option<&str>) -> egui::Response {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 56.0), Sense::click());
    let p = palette(ui);
    let painter = ui.painter_at(rect);
    let fill = if selected {
        p.pick
    } else if response.hovered() {
        p.side_hover
    } else {
        Color32::TRANSPARENT
    };
    painter.rect_filled(rect, CornerRadius::same(9), fill);

    let meta = &row.meta;
    let (text, soft, red) = if selected {
        (p.pick_text, p.pick_soft, p.pick_red)
    } else {
        (p.side_text, p.side_soft, p.side_red)
    };
    let left = rect.left() + 12.0;
    let time = meta.started.format("%H:%M").to_string();
    painter.text(egui::pos2(left, rect.top() + 10.0), Align2::LEFT_TOP, &time, medium(13.5), soft);
    let title_left = left + 50.0;
    let title = one_line(ui, &call_title(meta), semibold(15.0), text, rect.right() - title_left - 10.0);
    painter.galley(egui::pos2(title_left, rect.top() + 8.0), title, text);

    let (status, tone) = row_status(meta, busy);
    let color = match tone {
        Tone::Quiet => soft,
        Tone::Busy => text,
        Tone::Alert => red,
    };
    let mut line = format!("{} min", minutes(meta));
    if !status.is_empty() {
        line.push_str(" · ");
        line.push_str(&status);
    }
    let second = one_line(ui, &line, FontId::proportional(13.0), color, rect.right() - title_left - 10.0);
    painter.galley(egui::pos2(title_left, rect.top() + 30.0), second, color);
    response
}

fn summary_card(ui: &mut egui::Ui, meta: &CallMeta, running: bool) {
    let p = palette(ui);
    egui::Frame::new()
        .fill(p.tint)
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(20))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(tr!("Summary", "Samenvatting")).font(bold(18.0)).color(p.accent));
            ui.add_space(6.0);
            match &meta.summary {
                Some(summary) => {
                    ui.label(RichText::new(&summary.summary).size(16.0));
                    if !summary.actions.is_empty() {
                        ui.add_space(10.0);
                        ui.label(RichText::new(tr!("Actions", "Acties")).font(semibold(15.0)));
                        ui.add_space(2.0);
                        for action in &summary.actions {
                            ui.horizontal_top(|ui| {
                                ui.label("•");
                                ui.add(egui::Label::new(action).wrap());
                            });
                        }
                    }
                    ui.add_space(8.0);
                    ui.label(RichText::new(tr!("Written by {}", "Geschreven door {}", summary.model)).small().weak());
                }
                None if running => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(tr!("Summarising…", "Samenvatten…"));
                    });
                }
                None => {
                    ui.label(RichText::new(match meta.status {
                        CallStatus::Filed | CallStatus::Transcribed => {
                            tr!(
                                "No summary yet. Prammm writes one in the background; \"Summarise again\" starts it now.",
                                "Nog geen samenvatting. Prammm maakt er een op de achtergrond; met \"Samenvatten\" begint dat nu."
                            )
                        }
                        _ => tr!("The summary follows the transcript.", "De samenvatting volgt na het transcript."),
                    }).weak());
                }
            }
        });
}

/// A turn as one wrapped paragraph: time, speaker, text, with search hits marked.
fn turn_job(ui: &egui::Ui, turn: &Turn, search: &str) -> LayoutJob {
    let p = palette(ui);
    let speaker_color = match turn.speaker {
        Speaker::Me => p.accent,
        Speaker::Others => p.others,
    };
    let mut job = LayoutJob::default();
    job.append(
        &format_time(turn.start),
        0.0,
        TextFormat { font_id: FontId::proportional(13.0), color: p.text_soft, ..Default::default() },
    );
    job.append(
        &match turn.speaker {
            Speaker::Me => tr!("Me", "Ik"),
            Speaker::Others => tr!("Others", "Anderen"),
        },
        10.0,
        TextFormat { font_id: semibold(15.0), color: speaker_color, ..Default::default() },
    );
    let normal = TextFormat { font_id: FontId::proportional(15.0), color: p.text, ..Default::default() };
    let hit = TextFormat {
        background: p.mark,
        ..normal.clone()
    };
    let text = turn.text.as_str();
    let lower = text.to_lowercase();
    let terms: Vec<&str> = search.split_whitespace().collect();
    // Byte offsets line up only when lowercasing kept the length (true for most text).
    if terms.is_empty() || lower.len() != text.len() {
        job.append(text, 8.0, normal);
        return job;
    }
    let mut marks = vec![false; text.len()];
    for term in terms {
        let mut from = 0;
        while let Some(at) = lower[from..].find(term) {
            let start = from + at;
            marks[start..start + term.len()].iter_mut().for_each(|m| *m = true);
            from = start + term.len();
        }
    }
    let mut start = 0;
    let mut leading = 8.0;
    while start < text.len() {
        let marked = marks[start];
        let mut end = start;
        while end < text.len() && marks[end] == marked {
            end += 1;
        }
        while !text.is_char_boundary(end) {
            end += 1;
        }
        job.append(&text[start..end], leading, if marked { hit.clone() } else { normal.clone() });
        leading = 0.0;
        start = end;
    }
    job
}

fn one_line(ui: &egui::Ui, text: &str, font: FontId, color: Color32, width: f32) -> Arc<egui::Galley> {
    let mut job = LayoutJob::single_section(text.to_string(), TextFormat { font_id: font, color, ..Default::default() });
    job.wrap = TextWrapping {
        max_width: width.max(10.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    ui.painter().layout_job(job)
}

/// The title, or "Call at 14:00" while there is none.
fn call_title(meta: &CallMeta) -> String {
    let time = meta.started.format("%H:%M");
    meta.known_title().unwrap_or_else(|| tr!("Call at {time}", "Gesprek om {time}"))
}

fn title_source_label(meta: &CallMeta) -> Option<String> {
    match meta.filing.as_ref()?.title_source.as_str() {
        "manual" => Some(tr!("title typed by you", "titel door jou getypt")),
        "calendar" => Some(tr!("title from the calendar", "titel uit de agenda")),
        "ai" => Some(tr!("title suggested from the transcript", "titel voorgesteld op basis van het transcript")),
        _ => None,
    }
}

fn project_label(meta: &CallMeta) -> String {
    match meta.filing.as_ref().map(|f| f.project.as_str()) {
        Some("inbox") => "Inbox".into(),
        Some("internal") => tr!("Internal", "Intern"),
        Some(client) => client.into(),
        None => tr!("not filed", "niet opgeslagen"),
    }
}

fn folder_choice_label(choice: &str) -> String {
    match choice.to_lowercase().as_str() {
        "inbox" => "Inbox".into(),
        "internal" => tr!("Internal", "Intern"),
        _ => Path::new(choice)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| choice.to_string()),
    }
}

/// How a call's status is coloured in the list.
enum Tone {
    Quiet,
    Busy,
    Alert,
}

fn row_status(meta: &CallMeta, busy: Option<&str>) -> (String, Tone) {
    if let Some(verb) = busy {
        let text = if verb == "summarize" {
            tr!("summarising…", "samenvatten…")
        } else {
            tr!("filing…", "opslaan…")
        };
        return (text, Tone::Busy);
    }
    match meta.status {
        CallStatus::Recording => (tr!("recording now", "wordt nu opgenomen"), Tone::Alert),
        CallStatus::Recorded => (tr!("waiting to be transcribed", "wacht op uitschrijven"), Tone::Quiet),
        CallStatus::Transcribing => (tr!("transcribing…", "uitschrijven…"), Tone::Busy),
        CallStatus::Transcribed => (tr!("not filed", "niet opgeslagen"), Tone::Alert),
        CallStatus::Failed => (tr!("failed", "mislukt"), Tone::Alert),
        CallStatus::Filed => {
            let mut text = project_label(meta);
            if meta.summary.is_none() {
                text.push_str(&tr!(" · no summary", " · geen samenvatting"));
            }
            (text, Tone::Quiet)
        }
    }
}

fn problems(meta: &CallMeta) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(error) = &meta.error
        && matches!(meta.status, CallStatus::Failed | CallStatus::Transcribed)
    {
        out.push(error.clone());
    }
    if meta.summary.is_none()
        && let Some(error) = &meta.summary_error
    {
        out.push(tr!("Summary: {error}", "Samenvatting: {error}"));
    }
    if let Some(f) = &meta.filing
        && !f.calendar_checked
    {
        out.push(tr!(
            "The calendar was not available (Outlook was closed). Prammm tries again; \"File again\" does it now.",
            "De agenda was niet beschikbaar (Outlook was dicht). Prammm probeert het later opnieuw; met \"Opnieuw opslaan\" gebeurt het nu."
        ));
    }
    out
}

fn when_line(meta: &CallMeta) -> String {
    let end = meta.ended.unwrap_or_else(Local::now);
    format!(
        "{} {} · {}–{} · {} min",
        lang::day_and_month(meta.started.date_naive()),
        meta.started.format("%Y"),
        meta.started.format("%H:%M"),
        end.format("%H:%M"),
        minutes(meta)
    )
}

fn minutes(meta: &CallMeta) -> i64 {
    let end = meta.ended.unwrap_or_else(Local::now);
    (end - meta.started).num_minutes().max(0)
}

fn day_label(day: NaiveDate, today: NaiveDate) -> String {
    match (today - day).num_days() {
        0 => tr!("Today", "Vandaag"),
        1 => tr!("Yesterday", "Gisteren"),
        _ => lang::day_and_month(day),
    }
}

/// Title, summary, actions and folder, lowercased, for the search box.
fn searchable(meta: &CallMeta) -> String {
    let mut text = call_title(meta);
    text.push(' ');
    text.push_str(&project_label(meta));
    if let Some(s) = &meta.summary {
        text.push(' ');
        text.push_str(&s.summary);
        for a in &s.actions {
            text.push(' ');
            text.push_str(a);
        }
    }
    text.to_lowercase()
}

fn error_color(ui: &egui::Ui) -> Color32 {
    palette(ui).red
}

fn ok_color(ui: &egui::Ui) -> Color32 {
    palette(ui).accent
}

/// The Prammm logo.
fn window_icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../../assets/prammm-256.png")).unwrap_or_default()
}

fn load_logo(ctx: &egui::Context) -> egui::TextureHandle {
    let icon = window_icon();
    let size = [icon.width as usize, icon.height as usize];
    let image = egui::ColorImage::from_rgba_unmultiplied(size, &icon.rgba);
    let options = egui::TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..egui::TextureOptions::LINEAR };
    ctx.load_texture("logo", image, options)
}
