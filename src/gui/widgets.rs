//! Shared small widgets and colors

use eframe::egui::{self, vec2, Color32, Stroke};

/// Search highlight background (translucent amber, readable in light and dark themes)
pub(crate) const HIGHLIGHT: Color32 = Color32::from_rgba_premultiplied(90, 70, 0, 90);

/// Prompt bar / find-all panel background: light beige (light theme), dark brown (dark theme)
pub(crate) fn search_frame(style: &egui::Style) -> egui::Frame {
    let fill = if style.visuals.dark_mode { Color32::from_rgb(56, 50, 36) } else { Color32::from_rgb(246, 238, 210) };
    egui::Frame::side_top_panel(style).fill(fill)
}

/// Toolbar panel: gray background
pub(crate) fn toolbar_frame(style: &egui::Style) -> egui::Frame {
    let fill = if style.visuals.dark_mode { Color32::from_gray(60) } else { Color32::from_gray(224) };
    egui::Frame::side_top_panel(style).fill(fill)
}

/// Remove this frame's Enter key events: a single-line field used the Enter, and widgets drawn later
/// (the text view that just got focus) must not see it again
pub(crate) fn consume_enter(ui: &egui::Ui) {
    ui.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Key { key: egui::Key::Enter, .. })));
}

/// Accent of primary dialog buttons
const ACCENT: Color32 = Color32::from_rgb(0x2f, 0x6f, 0xd6);
const ACCENT_HOVER: Color32 = Color32::from_rgb(0x24, 0x5c, 0xb8);

/// Modal frame of message dialogs: padding, rounded corners, shadow
pub(crate) fn dialog_frame(style: &egui::Style) -> egui::Frame {
    egui::Frame::popup(style).inner_margin(egui::Margin::same(12)).corner_radius(10)
}

/// Dialog header: a large icon next to the title and message
pub(crate) fn dialog_header(ui: &mut egui::Ui, icon: &str, color: Color32, title: &str, text: &str) {
    ui.horizontal_top(|ui| {
        ui.label(egui::RichText::new(icon).size(30.0).color(color));
        ui.add_space(8.0);
        ui.vertical(|ui| {
            ui.add_space(2.0);
            ui.label(egui::RichText::new(title).size(17.0).strong());
            ui.add_space(4.0);
            ui.label(text);
        });
    });
}

/// Dialog button; the primary one is filled with the accent color
pub(crate) fn dialog_button(ui: &mut egui::Ui, text: &str, primary: bool) -> egui::Response {
    let size = vec2(84.0, 30.0);
    if !primary {
        return ui.add(egui::Button::new(text).min_size(size).corner_radius(6));
    }
    let id = ui.next_auto_id();
    let hovered = ui.ctx().read_response(id).is_some_and(|r| r.hovered());
    let fill = if hovered { ACCENT_HOVER } else { ACCENT };
    let text = egui::RichText::new(text).color(Color32::WHITE).strong();
    ui.add(egui::Button::new(text).min_size(size).corner_radius(6).fill(fill).stroke(Stroke::NONE))
}

/// Row of dialog buttons aligned right; `add` adds them right to left (rightmost first)
pub(crate) fn dialog_buttons(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(10.0);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        add(ui);
    });
}

/// Close button: draws its own X instead of "✖" (that glyph comes from a fallback font with a different baseline)
pub(crate) fn close_button(ui: &mut egui::Ui) -> egui::Response {
    let h = ui.spacing().interact_size.y;
    let resp = ui.add(egui::Button::new("").min_size(vec2(h, h)));
    let c = resp.rect.center();
    let r = (h * 0.22).round();
    let stroke = Stroke::new(1.5, ui.style().interact(&resp).fg_stroke.color);
    ui.painter().line_segment([c + vec2(-r, -r), c + vec2(r, r)], stroke);
    ui.painter().line_segment([c + vec2(-r, r), c + vec2(r, -r)], stroke);
    resp
}
