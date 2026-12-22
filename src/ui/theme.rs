//! The look of the Prammm window: its font, the colours of the stamp logo, and the few widgets
//! that egui does not draw the way we want.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Response,
    RichText, Shadow, Stroke, TextStyle, Theme, Visuals,
    style::WidgetVisuals,
};

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub struct Palette {
    /// Behind everything on the right.
    pub canvas: Color32,
    /// Settings sections, buttons and menus.
    pub card: Color32,
    /// The summary, set apart from the transcript.
    pub tint: Color32,
    pub field: Color32,
    pub line: Color32,
    /// Lines around things you can click or type in.
    pub control_line: Color32,
    pub text: Color32,
    pub text_soft: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub on_accent: Color32,
    pub red: Color32,
    /// The other people in the transcript.
    pub others: Color32,
    /// Search hits.
    pub mark: Color32,

    pub side: Color32,
    pub side_hover: Color32,
    pub side_field: Color32,
    pub side_text: Color32,
    pub side_soft: Color32,
    pub side_red: Color32,
    /// The selected call.
    pub pick: Color32,
    pub pick_text: Color32,
    pub pick_soft: Color32,
    pub pick_red: Color32,
}

static LIGHT: Palette = Palette {
    canvas: rgb(0xFBF8EF),
    card: rgb(0xFFFFFF),
    tint: rgb(0xE1EDE4),
    field: rgb(0xFFFFFF),
    line: rgb(0xE6DFCB),
    control_line: rgb(0x8FA398),
    text: rgb(0x14241E),
    text_soft: rgb(0x47594F),
    accent: rgb(0x2B5C4E),
    accent_hover: rgb(0x1F4A3E),
    on_accent: rgb(0xFBF8EF),
    red: rgb(0xB7371A),
    others: rgb(0xA8401C),
    mark: rgb(0xFFDD7A),
    side: rgb(0x2B5C4E),
    side_hover: rgb(0x376B5C),
    side_field: rgb(0x1F483D),
    side_text: rgb(0xF8F3E3),
    side_soft: rgb(0xC9DACD),
    side_red: rgb(0xFFBFA8),
    pick: rgb(0xF5EFDD),
    pick_text: rgb(0x14241E),
    pick_soft: rgb(0x47594F),
    pick_red: rgb(0xB7371A),
};

static DARK: Palette = Palette {
    canvas: rgb(0x121A17),
    card: rgb(0x1B2622),
    tint: rgb(0x1D3A31),
    field: rgb(0x0E1512),
    line: rgb(0x2C3A34),
    control_line: rgb(0x587066),
    text: rgb(0xF3EEDF),
    text_soft: rgb(0xB4C3B9),
    accent: rgb(0x8FD0B6),
    accent_hover: rgb(0xA9E0C9),
    on_accent: rgb(0x0F211B),
    red: rgb(0xFF967A),
    others: rgb(0xFFAE85),
    mark: rgb(0x6B5200),
    side: rgb(0x1B3F35),
    side_hover: rgb(0x265044),
    side_field: rgb(0x122C25),
    side_text: rgb(0xF8F3E3),
    side_soft: rgb(0xB9CDBF),
    side_red: rgb(0xFFB59C),
    pick: rgb(0xF0E9D5),
    pick_text: rgb(0x14241E),
    pick_soft: rgb(0x47594F),
    pick_red: rgb(0xB7371A),
};

pub fn palette(ui: &egui::Ui) -> &'static Palette {
    if ui.visuals().dark_mode { &DARK } else { &LIGHT }
}

pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("medium".into()))
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

pub fn setup(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    for (theme, palette) in [(Theme::Light, &LIGHT), (Theme::Dark, &DARK)] {
        ctx.set_visuals_of(theme, visuals(theme, palette));
    }
    ctx.all_styles_mut(|style| {
        style.text_styles.insert(TextStyle::Body, FontId::proportional(15.0));
        style.text_styles.insert(TextStyle::Button, medium(14.5));
        style.text_styles.insert(TextStyle::Small, FontId::proportional(13.0));
        style.text_styles.insert(TextStyle::Heading, bold(20.0));
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.interact_size.y = 30.0;
        style.spacing.icon_width = 18.0;
        style.spacing.icon_width_inner = 10.0;
        style.spacing.icon_spacing = 8.0;
    });
}

/// Schibsted Grotesk, shipped with the app so that Windows and Mac look the same. Letters it
/// lacks (Greek, Cyrillic) come from Segoe UI on Windows, then from egui's own fonts.
fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let mut fallback = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    if let Some(windir) = std::env::var_os("WINDIR") {
        let segoe = std::path::Path::new(&windir).join("Fonts").join("segoeui.ttf");
        if let Ok(bytes) = std::fs::read(segoe) {
            fonts.font_data.insert("segoe".into(), Arc::new(FontData::from_owned(bytes)));
            fallback.insert(0, "segoe".into());
        }
    }
    let weights: [(&str, FontFamily, &'static [u8]); 4] = [
        ("regular", FontFamily::Proportional, include_bytes!("../../assets/fonts/SchibstedGrotesk-Regular.ttf")),
        ("medium", FontFamily::Name("medium".into()), include_bytes!("../../assets/fonts/SchibstedGrotesk-Medium.ttf")),
        ("semibold", FontFamily::Name("semibold".into()), include_bytes!("../../assets/fonts/SchibstedGrotesk-SemiBold.ttf")),
        ("bold", FontFamily::Name("bold".into()), include_bytes!("../../assets/fonts/SchibstedGrotesk-Bold.ttf")),
    ];
    for (weight, family, bytes) in weights {
        let name = format!("schibsted-{weight}");
        fonts.font_data.insert(name.clone(), Arc::new(FontData::from_static(bytes)));
        let mut list = vec![name];
        list.extend(fallback.iter().cloned());
        fonts.families.insert(family, list);
    }
    fonts
}

fn visuals(theme: Theme, p: &Palette) -> Visuals {
    let mut v = theme.default_visuals();
    let radius = CornerRadius::same(7);
    let widget = |fill: Color32, line: Color32, text: Color32| WidgetVisuals {
        bg_fill: fill,
        weak_bg_fill: fill,
        bg_stroke: Stroke::new(1.0, line),
        corner_radius: radius,
        fg_stroke: Stroke::new(1.5, text),
        expansion: 0.0,
    };
    v.widgets.noninteractive = widget(p.card, p.line, p.text);
    v.widgets.noninteractive.fg_stroke.width = 1.0;
    v.widgets.inactive = widget(p.card, p.control_line, p.accent);
    v.widgets.hovered = widget(p.tint, p.accent, p.accent_hover);
    // egui also takes the colour of strong text from `active`.
    v.widgets.active = widget(p.tint, p.accent, p.text);
    v.widgets.open = widget(p.tint, p.accent, p.text);
    v.weak_text_color = Some(p.text_soft);
    v.selection.bg_fill = if v.dark_mode { rgb(0x2F6152) } else { rgb(0xBFDDCC) };
    v.selection.stroke = Stroke::new(1.5, p.accent);
    v.hyperlink_color = p.accent;
    v.extreme_bg_color = p.field;
    v.text_edit_bg_color = Some(p.field);
    v.faint_bg_color = p.tint;
    v.error_fg_color = p.red;
    v.panel_fill = p.canvas;
    v.window_fill = p.card;
    v.window_stroke = Stroke::new(1.0, p.line);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.popup_shadow = Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(40) };
    v
}

/// Colours for the widgets on the green sidebar.
pub fn sidebar_visuals(ui: &mut egui::Ui) {
    let p = palette(ui);
    let v = ui.visuals_mut();
    let clear = Color32::TRANSPARENT;
    for (w, fill, line) in [
        (&mut v.widgets.noninteractive, clear, clear),
        (&mut v.widgets.inactive, p.side_hover, clear),
        (&mut v.widgets.hovered, p.side_hover, p.side_soft),
        (&mut v.widgets.active, p.side_field, p.side_soft),
    ] {
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.bg_stroke = Stroke::new(1.0, line);
        w.fg_stroke.color = p.side_text;
    }
    v.weak_text_color = Some(p.side_soft);
    v.text_edit_bg_color = Some(p.side_field);
    v.extreme_bg_color = p.side_field;
    v.selection.bg_fill = p.pick;
    v.selection.stroke = Stroke::new(1.5, p.pick_text);
}

/// A one-line text field, with its text as dark as the rest rather than in the buttons' green.
pub fn field<'t>(ui: &egui::Ui, text: &'t mut String) -> egui::TextEdit<'t> {
    egui::TextEdit::singleline(text).text_color(palette(ui).text).margin(Margin::symmetric(10, 6))
}

pub fn text_box<'t>(ui: &egui::Ui, text: &'t mut String) -> egui::TextEdit<'t> {
    egui::TextEdit::multiline(text).text_color(palette(ui).text).margin(Margin::symmetric(10, 6))
}

/// The button for the main thing to do.
pub fn primary_button(ui: &mut egui::Ui, text: &str) -> Response {
    let p = palette(ui);
    ui.scope(|ui| {
        let widgets = &mut ui.visuals_mut().widgets;
        for (w, fill) in [
            (&mut widgets.inactive, p.accent),
            (&mut widgets.hovered, p.accent_hover),
            (&mut widgets.active, p.accent_hover),
        ] {
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0, fill);
            w.fg_stroke.color = p.on_accent;
        }
        ui.button(text)
    })
    .inner
}

/// A checkbox that is filled with the accent colour when it is on.
pub fn checkbox(ui: &mut egui::Ui, on: &mut bool, label: &str) -> Response {
    let p = palette(ui);
    ui.scope(|ui| {
        let checked = *on;
        let widgets = &mut ui.visuals_mut().widgets;
        for w in [&mut widgets.inactive, &mut widgets.hovered, &mut widgets.active] {
            w.corner_radius = CornerRadius::same(5);
            if checked {
                w.bg_fill = p.accent;
                w.bg_stroke = Stroke::new(1.0, p.accent);
                w.fg_stroke = Stroke::new(2.0, p.on_accent);
            } else {
                w.bg_fill = p.field;
                w.bg_stroke = Stroke::new(1.0, p.control_line);
            }
        }
        ui.checkbox(on, RichText::new(label).color(p.text))
    })
    .inner
}

pub fn radio<T: PartialEq>(ui: &mut egui::Ui, current: &mut T, value: T, label: &str) -> Response {
    let text = RichText::new(label).color(palette(ui).text);
    ui.radio_value(current, value, text)
}

/// A titled card.
pub fn section(ui: &mut egui::Ui, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    let p = palette(ui);
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(20))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).font(bold(18.0)).color(p.accent));
            ui.add_space(8.0);
            body(ui);
        });
    ui.add_space(16.0);
}
