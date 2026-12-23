//! The settings screen of the Prammm window: edits `config.toml` through `Config::save`.

use std::path::{Path, PathBuf};

use eframe::egui::{self, RichText};

use prammm::config::{Alias, Config, SummaryEngine, config_path};
use prammm::lang;
use prammm::platform;
use prammm::tr;

use super::theme::{bold, checkbox, field, medium, primary_button, radio, section, semibold, text_box};

/// What the user is editing, and the settings as they are on disk.
pub struct Settings {
    draft: Config,
    saved: Config,
    /// Text boxes for lists, one item per line (or comma separated for alias words).
    tenants: String,
    ignore: String,
    alias_words: Vec<String>,
    note: Option<(String, bool)>,
}

impl Settings {
    pub fn new(config: &Config) -> Self {
        let mut settings = Self {
            draft: config.clone(),
            saved: config.clone(),
            tenants: String::new(),
            ignore: String::new(),
            alias_words: Vec::new(),
            note: None,
        };
        settings.fill_text_boxes();
        settings
    }

    fn fill_text_boxes(&mut self) {
        self.tenants = self.draft.internal_tenant_ids.join("\n");
        self.ignore = self.draft.ignore_folders.join("\n");
        self.alias_words = self.draft.aliases.iter().map(|a| a.words.join(", ")).collect();
    }

    /// Picks up a change made to the file by hand, unless the screen has unsaved edits.
    pub fn refresh(&mut self, on_disk: &Config) {
        if *on_disk != self.saved && !self.is_dirty() {
            *self = Self::new(on_disk);
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.draft != self.saved
    }

    /// Draws the screen. Returns the settings when they were saved.
    pub fn show(&mut self, ui: &mut egui::Ui, client_folders: &[String]) -> Option<Config> {
        let mut saved = None;
        ui.set_max_width(780.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(tr!("Settings", "Instellingen")).font(bold(28.0)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button(tr!("Open settings file", "Instellingenbestand openen"))
                    .on_hover_text(config_path().display().to_string())
                    .clicked()
                {
                    let _ = platform::edit_text(&config_path());
                }
            });
        });

        // Always in view: Save when there is something to save, otherwise how things stand.
        ui.horizontal(|ui| {
            ui.set_min_height(34.0);
            if self.is_dirty() {
                if primary_button(ui, &tr!("Save", "Opslaan")).clicked() {
                    saved = self.save();
                }
                if ui.button(tr!("Undo changes", "Wijzigingen ongedaan maken")).clicked() {
                    *self = Self::new(&self.saved.clone());
                }
                match &self.note {
                    Some((text, true)) => ui.label(RichText::new(text).color(super::error_color(ui))),
                    _ => ui.label(tr!("Unsaved changes", "Niet opgeslagen")),
                };
            } else if let Some((text, error)) = &self.note {
                let color = if *error { super::error_color(ui) } else { super::ok_color(ui) };
                ui.label(RichText::new(text).font(medium(15.0)).color(color));
            } else {
                ui.label(RichText::new(tr!(
                    "Changes apply to the next call. \"File again\" on a call uses them now.",
                    "Wijzigingen gelden vanaf het volgende gesprek. \"Opnieuw opslaan\" bij een gesprek gebruikt ze nu."
                )).weak());
            }
        });
        ui.add_space(10.0);

        egui::ScrollArea::vertical()
            .id_salt("settings")
            .auto_shrink(false)
            .show(ui, |ui| {
                // Room for the scroll bar next to the cards.
                ui.set_max_width(ui.available_width() - 14.0);
                self.calls_section(ui);
                self.folders_section(ui);
                self.filing_section(ui, client_folders);
                self.recordings_section(ui);
                self.summary_section(ui);
                self.language_section(ui);
                self.update_section(ui);
                ui.add_space(20.0);
            });
        self.sync_text_boxes();
        if self.is_dirty() {
            self.note = None;
        }
        saved
    }

    fn save(&mut self) -> Option<Config> {
        self.sync_text_boxes();
        if let Err(e) = prammm::shortcut::parse(&self.draft.record_shortcut) {
            self.note = Some((tr!("Not saved: {e}", "Niet opgeslagen: {e}"), true));
            return None;
        }
        match self.draft.save() {
            Ok(()) => {
                self.saved = self.draft.clone();
                let missing = [&self.draft.clients_root, &self.draft.inbox, &self.draft.internal_folder]
                    .into_iter()
                    .filter(|p| !p.as_os_str().is_empty() && !p.is_dir())
                    .count();
                let text = if missing == 0 {
                    tr!("Saved", "Opgeslagen")
                } else {
                    tr!(
                        "Saved. {missing} folder(s) do not exist yet; Prammm creates them when it files a call.",
                        "Opgeslagen. {missing} map(pen) bestaan nog niet; Prammm maakt ze als er een gesprek in komt."
                    )
                };
                self.note = Some((text, false));
                Some(self.draft.clone())
            }
            Err(e) => {
                self.note = Some((tr!("Cannot save: {e:#}", "Kan niet opslaan: {e:#}"), true));
                None
            }
        }
    }

    fn sync_text_boxes(&mut self) {
        self.draft.internal_tenant_ids = lines(&self.tenants);
        self.draft.ignore_folders = lines(&self.ignore);
        for (alias, words) in self.draft.aliases.iter_mut().zip(&self.alias_words) {
            alias.words = words
                .split(',')
                .map(str::trim)
                .filter(|w| !w.is_empty())
                .map(String::from)
                .collect();
        }
    }

    fn calls_section(&mut self, ui: &mut egui::Ui) {
        section(ui, &tr!("Which calls are recorded", "Welke gesprekken worden opgenomen"), |ui| {
            label_with_help(
                ui,
                &tr!("Record calls in these apps by themselves", "Neem gesprekken in deze apps vanzelf op"),
                &tr!("Recording starts when the app uses the mic and ends a minute after the call.", "De opname begint als de app de microfoon gebruikt en stopt een minuut na het gesprek."),
            );
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 20.0;
                for app in prammm::sessions::APP_SETTINGS.iter().filter(|a| **a != "Browsers") {
                    app_checkbox(ui, &mut self.draft.watch_apps, app, app);
                }
            });
            ui.add_space(6.0);
            app_checkbox(
                ui,
                &mut self.draft.watch_apps,
                "Browsers",
                &tr!("Offer to record calls in a browser (Google Meet, Teams or Webex on the web)", "Stel voor om gesprekken in een browser op te nemen (Google Meet, Teams of Webex op het web)"),
            );
            ui.label(
                RichText::new(
                    tr!(
                        "Browsers also use the mic for other things, so Prammm shows a notification \
                         instead of recording by itself.",
                        "Browsers gebruiken de microfoon ook voor andere dingen. Daarom toont Prammm \
                         een melding en neemt het niet vanzelf op."
                    ),
                )
                .small()
                .weak(),
            );
            ui.add_space(12.0);

            label_with_help(
                ui,
                &tr!("Record now shortcut", "Sneltoets voor Nu opnemen"),
                &tr!(
                    "Records your mic and all audio, for any call or meeting. Press it again to stop. \
                     Leave it empty for no shortcut.",
                    "Neemt je microfoon en alle audio op, voor elk gesprek. Druk nog een keer om te \
                     stoppen. Laat leeg voor geen sneltoets."
                ),
            );
            ui.horizontal(|ui| {
                ui.add(
                    field(ui, &mut self.draft.record_shortcut)
                        .desired_width(200.0)
                        .hint_text(prammm::config::DEFAULT_SHORTCUT),
                );
                match prammm::shortcut::parse(&self.draft.record_shortcut) {
                    Ok(Some(_)) => {
                        ui.label(RichText::new(prammm::shortcut::display(&self.draft.record_shortcut)).strong());
                    }
                    Ok(None) => {
                        ui.label(RichText::new(tr!("No shortcut", "Geen sneltoets")).weak());
                    }
                    Err(e) => {
                        ui.label(RichText::new(e).color(super::error_color(ui)));
                    }
                }
            });
            ui.label(
                RichText::new(if cfg!(target_os = "macos") {
                    tr!(
                        "Write keys with +, such as Control+Option+R or Cmd+Shift+9.",
                        "Schrijf toetsen met +, zoals Control+Option+R of Cmd+Shift+9."
                    )
                } else {
                    tr!(
                        "Write keys with +, such as Ctrl+Alt+R or Ctrl+Shift+F9.",
                        "Schrijf toetsen met +, zoals Ctrl+Alt+R of Ctrl+Shift+F9."
                    )
                })
                .small()
                .weak(),
            );
        });
    }

    fn folders_section(&mut self, ui: &mut egui::Ui) {
        section(ui, &tr!("Where transcripts are saved", "Waar transcripten worden opgeslagen"), |ui| {
            ui.label(
                RichText::new(
                    tr!(
                        "To keep transcripts in Dropbox, OneDrive or Google Drive, pick folders inside it. \
                         Its desktop app then uploads every transcript Prammm writes.",
                        "Wil je transcripten in Dropbox, OneDrive of Google Drive? Kies dan mappen \
                         daarbinnen. De desktop-app daarvan uploadt elk transcript."
                    ),
                )
                .weak(),
            );
            ui.add_space(8.0);
            folder_field(
                ui,
                &tr!("Clients folder", "Klantenmap"),
                &tr!("One subfolder per client. A meeting whose title names a subfolder goes to its \"meetings\" folder.", "Eén submap per klant. Een gesprek met de naam van een submap in de titel komt daar in de map \"meetings\"."),
                &mut self.draft.clients_root,
            );
            folder_field(
                ui,
                &tr!("Inbox", "Inbox"),
                &tr!("Meetings that match no client and are not internal.", "Gesprekken die bij geen klant horen en niet intern zijn."),
                &mut self.draft.inbox,
            );
            folder_field(
                ui,
                &tr!("Internal meetings", "Interne gesprekken"),
                &tr!("Meetings organised inside your company that match no client.", "Gesprekken binnen je eigen bedrijf die bij geen klant horen."),
                &mut self.draft.internal_folder,
            );
        });
    }

    fn filing_section(&mut self, ui: &mut egui::Ui, client_folders: &[String]) {
        section(ui, &tr!("Filing", "Indelen in mappen"), |ui| {
            // Tenant ids come from the calendar's Teams links, which only Windows reads.
            if prammm::outlook::AVAILABLE {
                label_with_help(
                    ui,
                    &tr!("Your company's tenant ids", "De tenant-id's van je bedrijf"),
                    &tr!("One per line. The \"Tid\" in a Teams join link; `prammm doctor tenants` lists the ones in your recent meetings. Meetings from these tenants that match no client go to Internal.", "Eén per regel. De \"Tid\" in een Teams-link; `prammm doctor tenants` toont die van je recente gesprekken. Gesprekken van deze tenants die bij geen klant horen, gaan naar Intern."),
                );
                ui.add(
                    text_box(ui, &mut self.tenants)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY)
                        .font(egui::TextStyle::Monospace)
                        .hint_text("00000000-0000-0000-0000-000000000000"),
                );
                ui.add_space(10.0);
            }

            label_with_help(ui, &tr!("Client folders never matched", "Klantmappen die nooit worden gekozen"), &tr!("One per line, for names too generic to match a title.", "Eén per regel, voor namen die te algemeen zijn om in een titel te herkennen."));
            ui.add(
                text_box(ui, &mut self.ignore)
                    .desired_rows(2)
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(10.0);

            label_with_help(
                ui,
                &tr!("Folders that never receive transcripts", "Mappen die nooit transcripten krijgen"),
                &tr!("For example folders shared with others. Meetings that would go there go to the inbox.", "Bijvoorbeeld mappen die je met anderen deelt. Die gesprekken gaan naar de inbox."),
            );
            let mut remove = None;
            for (i, folder) in self.draft.exclude.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    let width = ui.available_width() - button_width(ui, &tr!("Remove", "Verwijderen"));
                    path_edit(ui, folder, width);
                    if ui.button(tr!("Remove", "Verwijderen")).clicked() {
                        remove = Some(i);
                    }
                });
            }
            if let Some(i) = remove {
                self.draft.exclude.remove(i);
            }
            if ui.button(tr!("Add folder…", "Map toevoegen…")).clicked()
                && let Some(folder) = pick_folder(&self.draft.clients_root)
            {
                self.draft.exclude.push(folder);
            }
            ui.add_space(10.0);

            label_with_help(
                ui,
                &tr!("Other names for a client", "Andere namen voor een klant"),
                &tr!("When a meeting title or organiser contains one of the words (comma separated), the transcript goes to that folder.", "Staat een van deze woorden (met komma's ertussen) in de titel of bij de organisator, dan gaat het transcript naar die map."),
            );
            let mut remove = None;
            for (i, alias) in self.draft.aliases.iter_mut().enumerate() {
                let Some(words) = self.alias_words.get_mut(i) else { continue };
                ui.horizontal(|ui| {
                    ui.add(
                        field(ui, words)
                            .desired_width(230.0)
                            .hint_text("ACME, Acme Corp"),
                    );
                    ui.label("→");
                    let current = alias.folder.to_string_lossy().into_owned();
                    egui::ComboBox::from_id_salt(("alias", i))
                        .selected_text(if current.is_empty() { tr!("Pick a folder", "Kies een map") } else { current.clone() })
                        .width(ui.available_width() - button_width(ui, &tr!("Remove", "Verwijderen")))
                        .height(360.0)
                        .show_ui(ui, |ui| {
                            for name in client_folders {
                                ui.selectable_value(&mut alias.folder, PathBuf::from(name), name);
                            }
                            ui.separator();
                            if ui.button(tr!("Another folder…", "Andere map…")).clicked()
                                && let Some(folder) = pick_folder(&self.draft.clients_root)
                            {
                                alias.folder = folder;
                            }
                        });
                    if ui.button(tr!("Remove", "Verwijderen")).clicked() {
                        remove = Some(i);
                    }
                });
            }
            if let Some(i) = remove {
                self.draft.aliases.remove(i);
                self.alias_words.remove(i);
            }
            if ui.button(tr!("Add a name", "Naam toevoegen")).clicked() {
                self.draft.aliases.push(Alias::default());
                self.alias_words.push(String::new());
            }
        });
    }

    fn recordings_section(&mut self, ui: &mut egui::Ui) {
        section(ui, &tr!("Recordings and calendar", "Opnames en agenda"), |ui| {
            ui.horizontal(|ui| {
                ui.label(tr!("Delete recordings after", "Verwijder opnames na"));
                ui.add(egui::DragValue::new(&mut self.draft.retention_days).range(0..=3650).suffix(tr!(" days", " dagen")));
                ui.label(
                    RichText::new(if self.draft.retention_days == 0 {
                        tr!("0 keeps them. Transcripts are always kept.", "Bij 0 blijven ze bewaard. Transcripten blijven altijd bewaard.")
                    } else {
                        tr!("Transcripts are always kept.", "Transcripten blijven altijd bewaard.")
                    })
                    .weak(),
                );
            });
            if prammm::outlook::AVAILABLE {
                checkbox(ui, &mut self.draft.outlook_fallback, &tr!("Read the meeting title and organiser from Outlook (classic Outlook, while it is open)", "Lees de titel en organisator uit Outlook (klassieke Outlook, als het open is)"),
                );
            } else {
                ui.label(
                    RichText::new(tr!("On a Mac the title comes from the summary; Outlook's calendar is only read on Windows.", "Op een Mac komt de titel uit de samenvatting; de agenda van Outlook wordt alleen op Windows gelezen."))
                        .weak(),
                );
            }
        });
    }

    fn language_section(&mut self, ui: &mut egui::Ui) {
        section(ui, &tr!("Language of Prammm", "Taal van Prammm"), |ui| {
            let language = &mut self.draft.language;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 20.0;
                radio(ui, language, lang::SYSTEM.into(), &tr!("Same as this computer", "Zoals deze computer"));
                radio(ui, language, "en".into(), "English");
                radio(ui, language, "nl".into(), "Nederlands");
            });
        });
    }

    fn update_section(&mut self, ui: &mut egui::Ui) {
        section(ui, &tr!("Updates", "Updates"), |ui| {
            checkbox(ui, &mut self.draft.auto_update, &tr!("Install new versions automatically, never during a call", "Installeer nieuwe versies automatisch, nooit tijdens een gesprek"));
            ui.label(
                RichText::new(tr!("This is version {}.", "Dit is versie {}.", env!("CARGO_PKG_VERSION"))).weak(),
            );
        });
    }

    fn summary_section(&mut self, ui: &mut egui::Ui) {
        let s = &mut self.draft.summary;
        section(ui, &tr!("Summaries", "Samenvattingen"), |ui| {
            checkbox(ui, &mut s.enabled, &tr!("Write a short summary and suggest a title after each call", "Maak na elk gesprek een korte samenvatting en stel een titel voor"));
            ui.add_enabled_ui(s.enabled, |ui| {
                ui.add_space(4.0);
                egui::Grid::new("summary").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
                    ui.label(tr!("Language", "Taal"));
                    summary_language(ui, &mut s.language);
                    ui.end_row();

                    ui.label(tr!("Model runs", "Model draait"));
                    ui.vertical(|ui| {
                        radio(ui, &mut s.engine, SummaryEngine::Local, &if cfg!(target_os = "macos") {
                            tr!("On this Mac (nothing leaves it)", "Op deze Mac (alles blijft hier)")
                        } else {
                            tr!("On this PC (nothing leaves it)", "Op deze pc (alles blijft hier)")
                        });
                        radio(ui, &mut s.engine, SummaryEngine::Server, &tr!("On a server (OpenAI-compatible, such as Ollama or LM Studio)", "Op een server (OpenAI-compatibel, zoals Ollama of LM Studio)"));
                    });
                    ui.end_row();

                    match s.engine {
                        SummaryEngine::Local => {
                            ui.label(tr!("Model file", "Modelbestand"));
                            ui.horizontal(|ui| {
                                ui.add(
                                    field(ui, &mut s.model_file)
                                        .desired_width(ui.available_width() - button_width(ui, &tr!("Browse…", "Bladeren…"))),
                                )
                                .on_hover_text(tr!("A GGUF file in the models folder, or a full path", "Een GGUF-bestand in de modellenmap, of een volledig pad"));
                                if ui.button(tr!("Browse…", "Bladeren…")).clicked()
                                    && let Some(file) = rfd::FileDialog::new()
                                        .add_filter("GGUF model", &["gguf"])
                                        .set_directory(prammm::paths::models_dir())
                                        .pick_file()
                                {
                                    s.model_file = file.to_string_lossy().into_owned();
                                }
                            });
                            ui.end_row();

                            ui.label(tr!("GPU layers", "GPU-lagen"));
                            ui.horizontal(|ui| {
                                let mut automatic = s.gpu_layers.is_none();
                                if checkbox(ui, &mut automatic, &tr!("Automatic", "Automatisch")).changed() {
                                    s.gpu_layers = if automatic { None } else { Some(99) };
                                }
                                if let Some(layers) = &mut s.gpu_layers {
                                    ui.add(egui::DragValue::new(layers).range(0..=999));
                                }
                            });
                            ui.end_row();

                            ui.label("Context");
                            ui.add(egui::DragValue::new(&mut s.num_ctx).range(2_048..=262_144).speed(256).suffix(" tokens"));
                            ui.end_row();
                        }
                        SummaryEngine::Server => {
                            ui.label(tr!("Server URL", "Server-URL"));
                            ui.add(
                                field(ui, &mut s.url)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("http://127.0.0.1:11434/v1"),
                            );
                            ui.end_row();

                            ui.label("Model");
                            ui.add(field(ui, &mut s.model).desired_width(260.0));
                            ui.end_row();

                            ui.label(tr!("API key variable", "Variabele met API-sleutel"));
                            ui.add(
                                field(ui, &mut s.api_key_env)
                                    .desired_width(260.0)
                                    .hint_text(tr!("none", "geen")),
                            )
                            .on_hover_text(tr!("The name of the environment variable that holds the key. Prammm never stores the key itself.", "De naam van de omgevingsvariabele met de sleutel. Prammm bewaart de sleutel zelf nooit."));
                            ui.end_row();
                        }
                    }

                    ui.label(tr!("Long transcripts", "Lange transcripten"));
                    ui.horizontal(|ui| {
                        ui.label(tr!("summarise in parts of", "samenvatten in delen van"));
                        ui.add(egui::DragValue::new(&mut s.max_chars).range(4_000..=1_000_000).speed(500));
                        ui.label(tr!("characters", "tekens"));
                    });
                    ui.end_row();
                });
            });
        });
    }
}

fn label_with_help(ui: &mut egui::Ui, label: &str, help: &str) {
    ui.label(RichText::new(label).font(semibold(15.0)));
    ui.label(RichText::new(help).small().weak());
    ui.add_space(2.0);
}

/// The summary's language: the computer's, English, Dutch, or any other by name.
fn summary_language(ui: &mut egui::Ui, language: &mut String) {
    let system = tr!("Same as this computer ({})", "Zoals deze computer ({})", shown_language(lang::system_language_name()));
    let listed = [lang::SYSTEM, "English", "Dutch"].contains(&language.as_str());
    ui.horizontal(|ui| {
        let selected = match language.as_str() {
            lang::SYSTEM => system.clone(),
            name if listed => shown_language(name),
            _ => tr!("Another language", "Een andere taal"),
        };
        egui::ComboBox::from_id_salt("summary language").selected_text(selected).width(260.0).show_ui(ui, |ui| {
            ui.selectable_value(language, lang::SYSTEM.to_string(), system);
            for name in ["English", "Dutch"] {
                ui.selectable_value(language, name.to_string(), shown_language(name));
            }
            if ui.selectable_label(!listed, tr!("Another language", "Een andere taal")).clicked() && listed {
                language.clear();
            }
        });
        if !listed {
            ui.add(field(ui, language).desired_width(160.0).hint_text("Norsk"));
        }
    });
}

/// A language as its own speakers write it.
fn shown_language(name: &str) -> String {
    match name {
        "Dutch" => "Nederlands".into(),
        "Norwegian" => "Norsk".into(),
        name => name.into(),
    }
}

/// A folder: its path, Browse and Open.
fn folder_field(ui: &mut egui::Ui, label: &str, help: &str, folder: &mut PathBuf) {
    label_with_help(ui, label, help);
    ui.horizontal(|ui| {
        let (browse, open) = (tr!("Browse…", "Bladeren…"), tr!("Open", "Openen"));
        let mut width = ui.available_width() - button_width(ui, &browse);
        if folder.is_dir() {
            width -= button_width(ui, &open);
        }
        path_edit(ui, folder, width);
        if ui.button(browse).clicked()
            && let Some(picked) = pick_folder(folder)
        {
            *folder = picked;
        }
        if folder.is_dir() && ui.button(open).clicked() {
            platform::open(folder);
        }
    });
    if !folder.as_os_str().is_empty() && !folder.is_dir() {
        ui.label(RichText::new(tr!("This folder does not exist yet.", "Deze map bestaat nog niet.")).small().weak());
    }
    ui.add_space(10.0);
}

/// The room a button takes at the end of a row, with the gap before it.
fn button_width(ui: &egui::Ui, text: &str) -> f32 {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let text = ui.painter().layout_no_wrap(text.into(), font, ui.visuals().text_color());
    // A text field is a little wider than the width it is given.
    const FIELD_EXTRA: f32 = 6.0;
    text.size().x + 2.0 * ui.spacing().button_padding.x + ui.spacing().item_spacing.x + FIELD_EXTRA
}

fn path_edit(ui: &mut egui::Ui, path: &mut PathBuf, width: f32) {
    let mut text = path.to_string_lossy().into_owned();
    if ui.add(field(ui, &mut text).desired_width(width.max(120.0)))
        .changed()
    {
        *path = PathBuf::from(text.trim());
    }
}

/// The system's folder picker, starting at `near` or the closest folder above it that exists.
fn pick_folder(near: &Path) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new();
    if let Some(start) = near.ancestors().find(|p| p.is_dir()) {
        dialog = dialog.set_directory(start);
    }
    dialog.pick_folder()
}

/// A checkbox that adds `setting` to `watch_apps`, or takes it out.
fn app_checkbox(ui: &mut egui::Ui, watch_apps: &mut Vec<String>, setting: &str, label: &str) {
    let mut on = watch_apps.iter().any(|a| a.eq_ignore_ascii_case(setting));
    if checkbox(ui, &mut on, label).changed() {
        watch_apps.retain(|a| !a.eq_ignore_ascii_case(setting));
        if on {
            watch_apps.push(setting.to_string());
        }
    }
}

fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}
