//! Shared small widgets and colors

use eframe::egui::{self, vec2, Color32, Stroke};

/// Search highlight background (translucent amber, readable in light and dark themes)
pub(crate) const HIGHLIGHT: Color32 = Color32::from_rgba_premultiplied(90, 70, 0, 90);

/// Prompt bar / find-all panel background: light beige (light theme), dark brown (dark theme)
pub(crate) fn search_frame(style: &egui::Style) -> egui::Frame {
    let fill = if style.visuals.dark_mode { Color32::from_rgb(56, 50, 36) } else { Color32::from_rgb(246, 238, 210) };
    egui::Frame::side_top_panel(style).fill(fill)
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
