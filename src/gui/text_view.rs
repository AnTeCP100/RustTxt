//! Text view component: draws visible lines, scrollbars, line numbers; handles keyboard / mouse / IME.
//! Used by the main editor and by each compare pane.

use crate::i18n::tr;
use crate::trf;
use super::*;
use super::widgets::HIGHLIGHT;
use crate::core::changes::Mark;

const SCROLLBAR_W: f32 = 14.0;
const PAD_X: f32 = 6.0;
/// Width of the line-select strip at the left edge
const SEL_STRIP_W: f32 = 8.0;
/// Change history bar (editor mode)
const CHANGE_W: f32 = 2.0;
const CHANGE_UNSAVED: Color32 = Color32::from_rgb(255, 150, 30);
const CHANGE_SAVED: Color32 = Color32::from_rgb(70, 180, 80);

fn normalize_newlines(s: &str, nl: &[u8]) -> Vec<u8> {
    let s = s.replace("\r\n", "\n");
    match nl {
        b"\r\n" => s.replace('\n', "\r\n").into_bytes(),
        // CR-only files (editor mode)
        b"\r" => s.replace('\n', "\r").into_bytes(),
        _ => s.into_bytes(),
    }
}

/// Scroll / cursor-follow / IME state of one text view
pub(crate) struct TextView {
    /// Start offset of the first visible line
    pub top: u64,
    /// Horizontal scroll (columns)
    pub col_off: usize,
    pub rows: usize,
    pub cols: usize,
    /// Scroll to the cursor this frame (0 = no, 1 = just visible, 2 = centered)
    pub follow: u8,
    /// Request keyboard focus this frame
    pub focus: bool,
    wheel_acc: f32,
    /// IME preedit text
    pub preedit: String,
    /// Area and row height of the last frame (compare bands)
    pub rect: Rect,
    pub line_h: f32,
    /// Widest line seen so far (columns): range of the horizontal scrollbar
    hmax: usize,
    /// Line start where a gutter selection started (line-select drag)
    line_anchor: u64,
}

/// Background and intra-line ranges for one line
pub(crate) struct LineDeco<'a> {
    pub bg: Color32,
    /// Byte ranges within the line content
    pub spans: &'a [std::ops::Range<usize>],
    pub span_bg: Color32,
}

/// Per-line decoration provided by the caller (compare mode)
pub(crate) trait Decor {
    /// Decoration of a 0-based line
    fn line(&self, line: u64) -> Option<LineDeco<'_>>;
    /// Marker drawn above the given line (lines that exist only on the other side are inserted there)
    fn gap_above(&self, line: u64) -> Option<Color32>;
    /// Frame around a line range (current difference); an empty range is drawn as a thick line
    fn frame(&self) -> Option<(std::ops::Range<u64>, Color32)> {
        None
    }
    /// Text colors of a line (syntax highlighting): byte ranges within the line content
    fn fg(&self, _line: u64) -> Option<&[(std::ops::Range<usize>, Color32)]> {
        None
    }
}

pub(crate) struct ViewOpts<'a> {
    pub font_size: f32,
    pub needle: Option<&'a Pattern>,
    pub decor: Option<&'a dyn Decor>,
    pub line_numbers: bool,
    /// Lowest allowed top line (compare mode: the last line stops at the middle)
    pub max_top: Option<u64>,
}

#[derive(Default)]
pub(crate) struct ViewOut {
    pub msg: Option<String>,
    pub focused: bool,
    /// Clicked or dragged in the text area this frame
    pub pointer: bool,
}

impl Default for TextView {
    fn default() -> Self {
        TextView { top: 0, col_off: 0, rows: 30, cols: 80, follow: 0, focus: false, wheel_acc: 0.0, preedit: String::new(), rect: Rect::NOTHING, line_h: 16.0, hmax: 0, line_anchor: 0 }
    }
}

impl TextView {
    pub fn focused() -> Self {
        TextView { focus: true, ..Default::default() }
    }

    /// 0-based line at the top of the view (None while the line index is not ready)
    pub fn top_line<D: TextDoc + ?Sized>(&self, d: &D) -> Option<u64> {
        d.line_of(self.top)
    }

    pub fn scroll_to_line<D: TextDoc + ?Sized>(&mut self, d: &D, line: u64) {
        if let Some(off) = d.offset_of_line(line) {
            self.top = off;
        }
    }

    pub fn show<D: TextDoc + ?Sized>(&mut self, ui: &mut egui::Ui, d: &mut D, o: &ViewOpts) -> ViewOut {
        let mut out = ViewOut::default();
        let rect = ui.available_rect_before_wrap();
        let resp = ui.allocate_rect(rect, Sense::click_and_drag());
        let id = resp.id;
        let ctx = ui.ctx().clone();
        let painter = ui.painter_at(rect);
        let visuals = ui.visuals().clone();
        painter.rect_filled(rect, 0.0, visuals.extreme_bg_color);

        let font = FontId::monospace(o.font_size);
        let (char_w, line_h) = ctx.fonts_mut(|f| (f.glyph_width(&font, '0'), f.row_height(&font)));
        let digits = if o.line_numbers { d.line_count().map_or(0, |n| n.to_string().len().max(3)) } else { 0 };
        let num_w = if digits > 0 { digits as f32 * char_w + 2.0 * PAD_X } else { 0.0 };
        let gutter_w = SEL_STRIP_W + num_w;
        // Horizontal scrollbar along the bottom; the text area ends above it
        let hb_rect = Rect::from_min_max(pos2(rect.left() + gutter_w, rect.bottom() - SCROLLBAR_W), pos2(rect.right() - SCROLLBAR_W, rect.bottom()));
        let rect = Rect::from_min_max(rect.left_top(), pos2(rect.right(), hb_rect.top()));
        let sb_rect = Rect::from_min_max(pos2(rect.right() - SCROLLBAR_W, rect.top()), rect.right_bottom());
        let text_rect = Rect::from_min_max(pos2(rect.left() + gutter_w + PAD_X, rect.top()), pos2(sb_rect.left(), rect.bottom()));
        self.rect = rect;
        self.line_h = line_h;
        self.rows = ((rect.height() / line_h).floor() as usize).max(1);
        self.cols = ((text_rect.width() / char_w).floor() as usize).max(1);
        let rows = self.rows;

        // ---- focus ----
        if resp.clicked() || resp.drag_started() || std::mem::take(&mut self.focus) {
            resp.request_focus();
        }
        ctx.memory_mut(|m| {
            m.set_focus_lock_filter(id, EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: false })
        });
        let focused = resp.has_focus();
        out.focused = focused;

        // ---- keyboard / text input ----
        if focused {
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                match ev {
                    Event::Text(t) if !t.is_empty() => {
                        d.insert(t.as_bytes());
                        self.follow = 1;
                    }
                    Event::Paste(t) => {
                        let b = normalize_newlines(&t, d.newline());
                        d.insert(&b);
                        d.break_undo_group();
                        self.follow = 1;
                    }
                    Event::Copy | Event::Cut => match d.selected_text() {
                        Some(Ok(s)) => {
                            ctx.copy_text(s);
                            if ev == Event::Cut {
                                d.delete_selection();
                                self.follow = 1;
                            }
                        }
                        Some(Err(m)) => out.msg = Some(m),
                        None => {}
                    },
                    Event::Ime(ImeEvent::Preedit { text, .. }) => self.preedit = text,
                    Event::Ime(ImeEvent::Commit(t)) => {
                        self.preedit.clear();
                        if !t.is_empty() {
                            d.insert(t.as_bytes());
                            self.follow = 1;
                        }
                    }
                    Event::Key { key, pressed: true, modifiers, .. } => {
                        if handle_key(d, key, modifiers, rows, &mut self.top) {
                            self.follow = 1;
                        }
                    }
                    _ => {}
                }
            }
        }

        // ---- mouse wheel ----
        if resp.hovered() {
            let delta = ctx.input(|i| i.smooth_scroll_delta);
            if delta.y != 0.0 {
                self.wheel_acc -= delta.y / line_h;
                let n = self.wheel_acc.trunc();
                if n != 0.0 {
                    self.top = d.move_lines(d.line_start(self.top.min(d.len())), n as i64);
                    self.wheel_acc -= n;
                }
            }
            if delta.x != 0.0 {
                let c = (self.col_off as f32 - delta.x / char_w).max(0.0);
                self.col_off = c.round() as usize;
            }
        }

        // ---- scrollbar ----
        let len = d.len();
        let total_lines = d.line_count();
        let track_h = sb_rect.height();
        let thumb_h = match total_lines {
            // max/min, not clamp: clamp panics when the view is shorter than 24 px
            Some(n) if n > 0 => (track_h * rows as f32 / n as f32).max(24.0).min(track_h),
            _ => 24.0,
        };
        let sb_resp = ui.interact(sb_rect, id.with("scrollbar"), Sense::click_and_drag());
        if sb_resp.is_pointer_button_down_on() && len > 0 {
            if let Some(p) = sb_resp.interact_pointer_pos() {
                let frac = ((p.y - sb_rect.top() - thumb_h / 2.0) / (track_h - thumb_h).max(1.0)).clamp(0.0, 1.0);
                self.top = d.line_start((frac as f64 * len as f64) as u64);
                if frac >= 1.0 {
                    self.top = d.move_lines(d.line_start(len), -(rows as i64 - 1));
                }
            }
        }

        // ---- horizontal scrollbar ----
        let hrange = self.hmax.max(self.col_off + self.cols).max(1);
        let hthumb_w = (hb_rect.width() * self.cols as f32 / hrange as f32).max(24.0).min(hb_rect.width());
        let hb_resp = ui.interact(hb_rect, id.with("hscrollbar"), Sense::click_and_drag());
        if hb_resp.is_pointer_button_down_on() {
            if let Some(p) = hb_resp.interact_pointer_pos() {
                let frac = ((p.x - hb_rect.left() - hthumb_w / 2.0) / (hb_rect.width() - hthumb_w).max(1.0)).clamp(0.0, 1.0);
                self.col_off = (frac * hrange.saturating_sub(self.cols) as f32).round() as usize;
            }
        }

        self.top = d.line_start(self.top.min(len));
        self.clamp_top(d, o.max_top);

        // ---- mouse click / drag selection ----
        let lines = visible_lines(d, self.top, rows);
        let press_origin = ctx.input(|i| i.pointer.press_origin());
        let on_sb = press_origin.is_some_and(|p| sb_rect.contains(p) || hb_rect.contains(p));
        let gutter_rect = Rect::from_min_max(rect.left_top(), pos2(rect.left() + gutter_w, rect.bottom()));
        let on_gutter = press_origin.is_some_and(|p| gutter_rect.contains(p));
        if on_gutter && (resp.is_pointer_button_down_on() || resp.drag_started()) {
            // Line selection: click selects the line, drag / shift-click extends by whole lines
            if let Some(p) = resp.interact_pointer_pos() {
                out.pointer = true;
                let pressed = ctx.input(|i| i.pointer.primary_pressed());
                let shift = ctx.input(|i| i.modifiers.shift);
                if !pressed && p.y < rect.top() {
                    self.top = d.move_lines(self.top, -1);
                    ctx.request_repaint();
                } else if !pressed && p.y > rect.bottom() {
                    self.top = d.move_lines(self.top, 1);
                    ctx.request_repaint();
                }
                let lines = visible_lines(d, self.top, rows);
                let line = d.line_start(pos_to_offset(d, &lines, p, rect.top(), text_rect.left(), line_h, char_w, 0));
                if pressed {
                    self.line_anchor = if shift { d.line_start(d.anchor().unwrap_or(d.cursor())) } else { line };
                }
                let after = |ls: u64| d.next_line(ls).unwrap_or(len);
                let (a, c) = if line >= self.line_anchor { (self.line_anchor, after(line)) } else { (after(self.line_anchor), line) };
                d.set_sel(Some(a), c);
                d.set_want_col(None);
                d.break_undo_group();
                self.follow = 1;
            }
        } else if !on_sb && (resp.is_pointer_button_down_on() || resp.drag_started()) {
            if let Some(p) = resp.interact_pointer_pos() {
                out.pointer = true;
                let pressed = ctx.input(|i| i.pointer.primary_pressed());
                let shift = ctx.input(|i| i.modifiers.shift);
                // Auto-scroll when dragging past the top / bottom edge
                if !pressed && p.y < rect.top() {
                    self.top = d.move_lines(self.top, -1);
                    ctx.request_repaint();
                } else if !pressed && p.y > rect.bottom() {
                    self.top = d.move_lines(self.top, 1);
                    ctx.request_repaint();
                }
                let lines = visible_lines(d, self.top, rows);
                let off = pos_to_offset(d, &lines, p, rect.top(), text_rect.left(), line_h, char_w, self.col_off);
                d.set_cursor(off, !pressed || shift);
                d.set_want_col(None);
                d.break_undo_group();
                self.follow = 1;
            }
        }
        if resp.double_clicked() && !on_gutter {
            select_word(d);
        }

        // ---- keep the cursor visible ----
        match std::mem::take(&mut self.follow) {
            0 => {}
            mode => {
                let cls = d.line_start(d.cursor());
                if mode == 2 {
                    if !lines.contains(&cls) || lines.len() < rows {
                        self.top = d.move_lines(cls, -(rows as i64 / 3));
                    }
                } else if cls < self.top {
                    self.top = cls;
                } else if !visible_lines(d, self.top, rows).contains(&cls) {
                    self.top = d.move_lines(cls, -(rows as i64 - 1));
                }
                let cx = d.col_of(cls, d.cursor()) + self.preedit.chars().count() * 2;
                let margin = (self.cols / 6).min(8);
                if cx < self.col_off + margin.min(self.col_off) {
                    self.col_off = cx.saturating_sub(margin);
                } else if cx + margin >= self.col_off + self.cols {
                    self.col_off = cx + margin + 1 - self.cols.min(cx + margin + 1);
                }
            }
        }

        self.clamp_top(d, o.max_top);

        // ---- drawing ----
        let lines = visible_lines(d, self.top, rows);
        let first_line = d.line_of(self.top);
        let cls = d.line_start(d.cursor());
        let sel = d.selection();
        let text_color = visuals.text_color();
        let weak = visuals.weak_text_color();
        let sel_color = visuals.selection.bg_fill;
        let col_x = |col: usize| text_rect.left() + (col as f32 - self.col_off as f32) * char_w;
        let row_rect = |y: f32| Rect::from_min_size(pos2(text_rect.left(), y), vec2(text_rect.width(), line_h));

        // Gutter: light gray with a divider so line numbers stand apart from the text
        let gutter_bg = if visuals.dark_mode { Color32::from_gray(40) } else { Color32::from_gray(238) };
        painter.rect_filled(gutter_rect, 0.0, gutter_bg);
        if num_w > 0.0 {
            let x = gutter_rect.right() - 0.5;
            painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(1.0, visuals.widgets.noninteractive.bg_stroke.color));
        }
        painter.rect_filled(
            Rect::from_min_max(rect.left_top(), pos2(rect.left() + SEL_STRIP_W, rect.bottom())),
            0.0,
            visuals.widgets.inactive.weak_bg_fill,
        );
        if resp.hovered() && ctx.pointer_hover_pos().is_some_and(|p| gutter_rect.contains(p)) {
            ctx.set_cursor_icon(egui::CursorIcon::Default);
        }
        let text_painter = painter.with_clip_rect(text_rect);
        let mut cursor_pos = None;
        for (r, &ls) in lines.iter().enumerate() {
            let y = rect.top() + r as f32 * line_h;
            let le = d.line_end(ls);
            let line_no = first_line.map(|fl| fl + r as u64);
            let deco = o.decor.zip(line_no).and_then(|(dc, n)| dc.line(n));
            if let Some(dc) = &deco {
                text_painter.rect_filled(row_rect(y), 0.0, dc.bg);
            } else if ls == cls {
                text_painter.rect_filled(row_rect(y), 0.0, visuals.faint_bg_color);
            }
            // Width for the horizontal scrollbar; very long lines are estimated by byte count
            let w = if le - ls <= 65536 { d.col_of(ls, le) } else { (le - ls) as usize };
            self.hmax = self.hmax.max(w + 1);
            // Bytes of this line within the visible range (shared by highlight and text)
            let need = ((self.col_off + self.cols) as u64 * 4 + 16).min(MAX_LINE_READ);
            let bytes = d.read(ls, le.min(ls + need));
            // Intra-line differences
            if let Some(dc) = &deco {
                for (c0, c1) in span_cols(&bytes, dc.spans) {
                    let r = Rect::from_min_max(pos2(col_x(c0), y), pos2(col_x(c1), y + line_h));
                    text_painter.rect_filled(r, 0.0, dc.span_bg);
                }
            }
            // Search highlight (drawn under the selection)
            if let Some(nd) = o.needle {
                for (c0, c1) in match_cols(&bytes, nd) {
                    let r = Rect::from_min_max(pos2(col_x(c0), y), pos2(col_x(c1), y + line_h));
                    text_painter.rect_filled(r, 2.0, HIGHLIGHT);
                }
            }
            // selection
            if let Some((s, e)) = sel {
                let next = d.next_line(ls).unwrap_or(len);
                if s < next.max(le + 1) && e > ls {
                    let c0 = if s <= ls { 0 } else { d.col_of(ls, s.min(le)) };
                    let c1 = if e > le { d.col_of(ls, le) + 1 } else { d.col_of(ls, e) };
                    let r = Rect::from_min_max(pos2(col_x(c0), y), pos2(col_x(c1), y + line_h));
                    text_painter.rect_filled(r, 0.0, sel_color);
                }
            }
            // line numbers
            if let Some(n) = line_no.filter(|_| num_w > 0.0) {
                painter.text(
                    pos2(rect.left() + gutter_w - PAD_X, y),
                    Align2::RIGHT_TOP,
                    (n + 1).to_string(),
                    font.clone(),
                    if ls == cls { text_color } else { weak },
                );
            }
            // text
            let fg = o.decor.zip(line_no).and_then(|(dc, n)| dc.fg(n)).unwrap_or(&[]);
            paint_line(&text_painter, &bytes, self.col_off, self.cols, text_rect.left(), y, char_w, &font, text_color, weak, fg);
            if ls == cls {
                cursor_pos = Some(pos2(col_x(d.col_of(ls, d.cursor())), y));
            }
        }

        // Change history: bar at the right edge of the gutter, triangles where lines were deleted
        if let (Some(ch), Some(fl)) = (d.changes().filter(|c| !c.is_empty()), first_line) {
            let x1 = gutter_rect.right() - 1.0;
            let x0 = x1 - CHANGE_W;
            let color = |m: Mark| match m {
                Mark::Unsaved => CHANGE_UNSAVED,
                Mark::Saved => CHANGE_SAVED,
            };
            for r in 0..lines.len() {
                if let Some(m) = ch.line(fl + r as u64) {
                    let y = rect.top() + r as f32 * line_h;
                    painter.rect_filled(Rect::from_min_max(pos2(x0, y), pos2(x1, y + line_h)), 0.0, color(m));
                }
            }
            let h = (line_h * 0.3).clamp(3.0, 6.0);
            for r in 0..=lines.len() {
                if let Some(m) = ch.del(fl + r as u64) {
                    let y = rect.top() + r as f32 * line_h;
                    let tip = pos2(x1, y);
                    let pts = vec![pos2(x0 - h, y - h), pos2(x0 - h, y + h), tip];
                    painter.add(egui::Shape::convex_polygon(pts, color(m), Stroke::NONE));
                }
            }
        }

        // Gap markers: above each visible line, and below the last line (insertion at EOF)
        if let (Some(dc), Some(fl)) = (o.decor, first_line) {
            for r in 0..=lines.len() {
                if let Some(c) = dc.gap_above(fl + r as u64) {
                    let y = rect.top() + r as f32 * line_h;
                    painter.line_segment([pos2(rect.left(), y), pos2(sb_rect.left(), y)], Stroke::new(2.0, c));
                }
            }
        }

        // Frame of the current difference
        if let (Some((r, c)), Some(fl)) = (o.decor.and_then(|dc| dc.frame()), first_line) {
            let y = |l: u64| rect.top() + (l as f32 - fl as f32) * line_h;
            let fp = painter.with_clip_rect(Rect::from_min_max(rect.left_top(), pos2(sb_rect.left(), rect.bottom())));
            if r.is_empty() {
                fp.line_segment([pos2(rect.left(), y(r.start)), pos2(sb_rect.left(), y(r.start))], Stroke::new(3.0, c));
            } else {
                let fr = Rect::from_min_max(pos2(rect.left() + 1.0, y(r.start)), pos2(sb_rect.left() - 1.0, y(r.end)));
                fp.rect_stroke(fr, 0.0, Stroke::new(2.0, c), egui::StrokeKind::Inside);
            }
        }

        // Cursor and IME preedit
        if let Some(mut cp) = cursor_pos {
            if !self.preedit.is_empty() {
                let g = text_painter.layout_no_wrap(self.preedit.clone(), font.clone(), text_color);
                let w = g.size().x;
                text_painter.rect_filled(Rect::from_min_size(cp, vec2(w, line_h)), 0.0, visuals.extreme_bg_color);
                text_painter.galley(cp, g, text_color);
                text_painter.line_segment([pos2(cp.x, cp.y + line_h - 1.0), pos2(cp.x + w, cp.y + line_h - 1.0)], Stroke::new(1.0, text_color));
                cp.x += w;
            }
            if focused {
                let caret = Rect::from_min_size(cp, vec2(2.0, line_h));
                text_painter.rect_filled(caret, 0.0, visuals.text_cursor.stroke.color);
                ctx.output_mut(|o| {
                    o.ime = Some(egui::output::IMEOutput {
                        purpose: IMEPurpose::Normal,
                        rect: text_rect,
                        cursor_rect: caret,
                        should_interrupt_composition: false,
                    })
                });
            }
        }

        // Scrollbar appearance
        painter.rect_filled(sb_rect, 0.0, visuals.faint_bg_color);
        if len > 0 {
            let frac = self.top as f32 / len as f32;
            let y = sb_rect.top() + frac * (track_h - thumb_h);
            let thumb = Rect::from_min_size(pos2(sb_rect.left() + 3.0, y), vec2(SCROLLBAR_W - 6.0, thumb_h));
            let c = if sb_resp.hovered() || sb_resp.dragged() { visuals.widgets.hovered.bg_fill } else { visuals.widgets.inactive.bg_fill };
            painter.rect_filled(thumb, 4.0, c);
        }
        painter.rect_filled(hb_rect, 0.0, visuals.faint_bg_color);
        let hrange = self.hmax.max(self.col_off + self.cols).max(1);
        let x = hb_rect.left() + self.col_off as f32 / hrange.saturating_sub(self.cols).max(1) as f32 * (hb_rect.width() - hthumb_w);
        let thumb = Rect::from_min_size(pos2(x.min(hb_rect.right() - hthumb_w), hb_rect.top() + 3.0), vec2(hthumb_w, SCROLLBAR_W - 6.0));
        let c = if hb_resp.hovered() || hb_resp.dragged() { visuals.widgets.hovered.bg_fill } else { visuals.widgets.inactive.bg_fill };
        painter.rect_filled(thumb, 4.0, c);
        out
    }

    /// Keep the top line at or above max_top
    fn clamp_top<D: TextDoc + ?Sized>(&mut self, d: &D, max_top: Option<u64>) {
        if let (Some(max), Some(top)) = (max_top, d.line_of(self.top)) {
            if top > max {
                self.scroll_to_line(d, max);
            }
        }
    }
}

impl App {
    /// Document area (normal mode): one pane, or two side by side
    pub(super) fn panes(&mut self, ui: &mut egui::Ui) {
        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        if self.tabs.is_empty() {
            self.pane_rects = [full, Rect::NOTHING];
            let painter = ui.painter_at(full);
            painter.rect_filled(full, 0.0, ui.visuals().extreme_bg_color);
            painter.text(full.center(), Align2::CENTER_CENTER, tr("拖放檔案到這裡，或按 Ctrl+O 開啟"), FontId::proportional(18.0), ui.visuals().weak_text_color());
            return;
        }
        if !self.split() {
            self.pane_rects = [full, Rect::NOTHING];
            self.pane(ui, full, 0);
            return;
        }
        let (l, gap, r) = super::tabs::split_rects(full, self.split_ratio);
        self.pane_rects = [l, r];
        // Drag the gap to resize
        let resp = ui.interact(gap, ui.scope_id().with("split_gap"), Sense::drag()).on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
        if resp.dragged() {
            if let Some(p) = resp.interact_pointer_pos() {
                self.split_ratio = ((p.x - full.left()) / full.width()).clamp(0.1, 0.9);
            }
        }
        let v = ui.visuals();
        let fill = if resp.hovered() || resp.dragged() { v.widgets.hovered.bg_fill } else { v.widgets.noninteractive.bg_stroke.color };
        ui.painter().rect_filled(gap, 0.0, fill);
        self.pane(ui, l, 0);
        self.pane(ui, r, 1);
    }

    /// The tab shown in pane p; focusing it makes it the active tab
    fn pane(&mut self, ui: &mut egui::Ui, rect: Rect, p: u8) {
        let Some(i) = self.shown_in(p) else { return };
        // A pending focus request of a tab that is not active would steal the keyboard
        if i != self.active {
            self.tabs[i].view.focus = false;
        }
        // The active tab is about to take the focus: the old focus here does not count
        let pending = self.cur().is_some_and(|t| t.view.focus);
        let mut hit = false;
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect).id_salt(("pane", p)), |ui| hit = self.tab_body(ui, i));
        if hit && !pending && i != self.active && i < self.tabs.len() {
            self.active = i;
            self.fix_panes();
        }
    }

    /// Draw tab i's document. Returns true if it has the keyboard focus or was clicked
    fn tab_body(&mut self, ui: &mut egui::Ui, i: usize) -> bool {
        let t = &mut self.tabs[i];
        if t.hex_mode {
            let Body::Big(d) = &mut t.body else { return false };
            let nd = if self.highlight { search_needle(d) } else { None };
            return t.hex.show(ui, d, self.font_size, &mut t.view.follow, &mut t.view.focus, &mut self.msg, nd.as_ref(), None);
        }
        let opts = |needle, decor| ViewOpts { font_size: self.font_size, needle, decor, line_numbers: true, max_top: None };
        let wanted = t.syntax_wanted(self.cmp_syntax);
        let out = match &mut t.body {
            Body::Big(d) => {
                let needle = if self.highlight { search_needle(d) } else { None };
                t.view.show(ui, d, &opts(needle.as_ref(), None))
            }
            Body::Edit(d) => {
                let needle = if self.highlight { search_needle(d) } else { None };
                super::ed_syntax::update(&mut t.syn, wanted, d, ui.visuals().dark_mode);
                if let super::ed_syntax::TabSyntax::On(s) = &mut t.syn {
                    if let Some(left) = s.pump() {
                        ui.ctx().request_repaint_after(left);
                    }
                    // Visible lines of the last frame; lines the background thread has not reached follow later
                    let top = t.view.top_line(d).unwrap_or(0);
                    if !s.prepare(d.rope(), top..top + t.view.rows as u64 + 2) {
                        ui.ctx().request_repaint_after(Duration::from_millis(30));
                    }
                }
                let decor = match &t.syn {
                    super::ed_syntax::TabSyntax::On(s) => Some(s.as_ref() as &dyn Decor),
                    _ => None,
                };
                t.view.show(ui, d, &opts(needle.as_ref(), decor))
            }
            Body::Loading(l) => {
                let rect = ui.available_rect_before_wrap();
                let resp = ui.allocate_rect(rect, Sense::click());
                let painter = ui.painter_at(rect);
                painter.rect_filled(rect, 0.0, ui.visuals().extreme_bg_color);
                painter.text(rect.center(), Align2::CENTER_CENTER, trf!("載入中… {name}", name = l.name), FontId::proportional(18.0), ui.visuals().weak_text_color());
                return resp.clicked();
            }
            // Released: click to reopen
            Body::Parked(_, name) if t.released => {
                let rect = ui.available_rect_before_wrap();
                let resp = ui.allocate_rect(rect, Sense::click());
                let painter = ui.painter_at(rect);
                painter.rect_filled(rect, 0.0, ui.visuals().extreme_bg_color);
                let text = trf!("已釋放「{name}」\n點一下重新開啟", name = name);
                painter.text(rect.center(), Align2::CENTER_CENTER, text, FontId::proportional(18.0), ui.visuals().weak_text_color());
                let clicked = resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
                if clicked {
                    t.released = false;
                    ui.ctx().request_repaint();
                }
                return clicked;
            }
            // Activated this frame: opened at the start of the next one
            Body::Parked(..) => {
                ui.ctx().request_repaint();
                return false;
            }
        };
        if let Some(m) = out.msg {
            self.msg = m;
        }
        out.focused || out.pointer
    }
}

/// Search string to highlight (last search; parsed bytes for hex search)
pub(crate) fn search_needle<D: TextDoc + ?Sized>(d: &D) -> Option<Pattern> {
    if d.last_search().trim().is_empty() {
        return None;
    }
    d.search_pattern().ok().filter(|p| !p.is_empty())
}

/// Display column ranges [start, end) of all matches in (the visible part of) a line. Walks the line's bytes once
fn match_cols(bytes: &[u8], needle: &Pattern) -> Vec<(usize, usize)> {
    let n = needle.len();
    let ranges: Vec<_> = needle.find_iter(bytes).into_iter().map(|s| s..s + n).collect();
    span_cols(bytes, &ranges)
}

/// Display column ranges of byte ranges within a line; ranges past the read bytes are clipped
fn span_cols(bytes: &[u8], ranges: &[std::ops::Range<usize>]) -> Vec<(usize, usize)> {
    if ranges.is_empty() {
        return Vec::new();
    }
    let mut pts: Vec<usize> = ranges.iter().flat_map(|r| [r.start.min(bytes.len()), r.end.min(bytes.len())]).collect();
    pts.sort_unstable();
    pts.dedup();
    let mut cols = Vec::with_capacity(pts.len());
    let (mut col, mut i) = (0, 0);
    for &p in &pts {
        while i < p {
            let (c, l) = decode(bytes, i);
            col += char_width(c, col);
            i += l;
        }
        cols.push(col);
    }
    let col_at = |p: usize| cols[pts.binary_search(&p.min(bytes.len())).unwrap()];
    ranges.iter().map(|r| (col_at(r.start), col_at(r.end))).filter(|(a, b)| a < b).collect()
}

/// Handle editor keys; returns true if the cursor or content changed
fn handle_key<D: TextDoc + ?Sized>(d: &mut D, key: Key, m: Modifiers, rows: usize, top: &mut u64) -> bool {
    let (shift, cmd) = (m.shift, m.command);
    let page = rows.saturating_sub(1).max(1) as i64;
    if !matches!(key, Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown) {
        d.set_want_col(None);
    }
    match key {
        Key::ArrowLeft => match d.selection() {
            Some((s, _)) if !shift => d.set_cursor(s, false),
            _ => d.set_cursor(d.prev_char(d.cursor()), shift),
        },
        Key::ArrowRight => match d.selection() {
            Some((_, e)) if !shift => d.set_cursor(e, false),
            _ => d.set_cursor(d.next_char(d.cursor()), shift),
        },
        Key::ArrowUp => d.move_vert(-1, shift),
        Key::ArrowDown => d.move_vert(1, shift),
        Key::PageUp => {
            d.move_vert(-page, shift);
            *top = d.move_lines(*top, -page);
        }
        Key::PageDown => {
            d.move_vert(page, shift);
            *top = d.move_lines(*top, page);
        }
        Key::Home if cmd => d.set_cursor(0, shift),
        Key::End if cmd => d.set_cursor(d.len(), shift),
        Key::Home => d.set_cursor(d.line_start(d.cursor()), shift),
        Key::End => d.set_cursor(d.line_end(d.cursor()), shift),
        Key::Backspace => d.backspace(),
        Key::Delete => d.delete_forward(),
        Key::Enter => d.insert_newline(),
        Key::Tab if !cmd => d.insert(b"\t"),
        Key::A if cmd => d.select_all(),
        Key::Z if cmd && shift => {
            d.redo();
        }
        Key::Z if cmd => {
            d.undo();
        }
        Key::Y if cmd => {
            d.redo();
        }
        Key::Escape => d.set_sel(None, d.cursor()),
        _ => return false,
    }
    true
}

/// Line start offsets of up to rows lines from top
fn visible_lines<D: TextDoc + ?Sized>(d: &D, top: u64, rows: usize) -> Vec<u64> {
    let mut v = Vec::with_capacity(rows);
    let mut off = Some(top);
    while let Some(ls) = off {
        if v.len() >= rows {
            break;
        }
        v.push(ls);
        off = d.next_line(ls);
    }
    v
}

#[allow(clippy::too_many_arguments)]
fn pos_to_offset<D: TextDoc + ?Sized>(d: &D, lines: &[u64], p: Pos2, top_y: f32, text_x: f32, line_h: f32, char_w: f32, col_off: usize) -> u64 {
    if p.y < top_y {
        return lines.first().copied().map_or(0, |ls| d.offset_at_col(ls, 0));
    }
    let row = ((p.y - top_y) / line_h).floor() as usize;
    let Some(&ls) = lines.get(row).or(lines.last()) else { return 0 };
    if row >= lines.len() && d.next_line(ls).is_none() {
        return d.len();
    }
    let col = ((p.x - text_x) / char_w + 0.5).max(0.0) as usize + col_off;
    d.offset_at_col(ls, col)
}

/// Double click: select the word under the cursor (alphanumerics/underscore, or a run of non-ASCII chars)
fn select_word<D: TextDoc + ?Sized>(d: &mut D) {
    let ls = d.line_start(d.cursor());
    let le = d.line_end(d.cursor());
    let a = ls.max(d.cursor().saturating_sub(4096));
    let bytes = d.read(a, le.min(d.cursor() + 4096));
    let class = |c: Option<char>| match c {
        Some(c) if c.is_alphanumeric() && c.is_ascii() || c == '_' => 1,
        Some(c) if c.is_whitespace() => 0,
        Some(c) if !c.is_ascii() && c.is_alphanumeric() => 3,
        _ => 2,
    };
    // split into chars
    let mut chars = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let (c, l) = decode(&bytes, i);
        chars.push((a + i as u64, a + (i + l) as u64, class(c)));
        i += l;
    }
    let Some(k) = chars.iter().position(|&(s, e, _)| s <= d.cursor() && d.cursor() < e).or(chars.len().checked_sub(1)) else { return };
    let cl = chars[k].2;
    let mut s = k;
    while s > 0 && chars[s - 1].2 == cl {
        s -= 1;
    }
    let mut e = k;
    while e + 1 < chars.len() && chars[e + 1].2 == cl {
        e += 1;
    }
    d.set_sel(Some(chars[s].0), chars[e].1);
}

/// Draw a line: ASCII runs are drawn together, other chars one by one on the column grid so they match the cursor position
#[allow(clippy::too_many_arguments)]
fn paint_line(
    p: &egui::Painter,
    bytes: &[u8],
    col_off: usize,
    cols: usize,
    x0: f32,
    y: f32,
    char_w: f32,
    font: &FontId,
    color: Color32,
    weak: Color32,
    fg: &[(std::ops::Range<usize>, Color32)],
) {
    let end = col_off + cols + 1;
    let mut run = String::new();
    let mut run_col = 0;
    let mut run_color = color;
    let flush = |run: &mut String, run_col: usize, run_color: Color32| {
        if !run.is_empty() {
            let x = x0 + (run_col - col_off) as f32 * char_w;
            p.text(pos2(x, y), Align2::LEFT_TOP, std::mem::take(run), font.clone(), run_color);
        }
    };
    // Color of the byte at i (fg ranges are sorted; k only moves forward)
    let mut k = 0;
    let mut color_at = |i: usize| {
        while k < fg.len() && fg[k].0.end <= i {
            k += 1;
        }
        fg.get(k).filter(|(r, _)| r.start <= i).map_or(color, |(_, c)| *c)
    };
    let (mut col, mut i) = (0, 0);
    while i < bytes.len() && col < end {
        let (c, l) = decode(bytes, i);
        let cw = char_width(c, col);
        let color = color_at(i);
        if col >= col_off {
            match c {
                Some(ch) if ch.is_ascii() && !ch.is_control() => {
                    if run.is_empty() || run_color != color {
                        flush(&mut run, run_col, run_color);
                        run_col = col;
                        run_color = color;
                    }
                    run.push(ch);
                }
                Some('\t') => flush(&mut run, run_col, run_color),
                other => {
                    flush(&mut run, run_col, run_color);
                    let x = x0 + (col - col_off) as f32 * char_w;
                    match other {
                        Some(ch) if !ch.is_control() => {
                            p.text(pos2(x, y), Align2::LEFT_TOP, ch.to_string(), font.clone(), color);
                        }
                        _ => {
                            p.text(pos2(x, y), Align2::LEFT_TOP, "·", font.clone(), weak);
                        }
                    }
                }
            }
        }
        col += cw;
        i += l;
    }
    flush(&mut run, run_col, run_color);
}

#[cfg(test)]
mod tests {
    use crate::core::pattern::Pattern;

    fn match_cols(bytes: &[u8], needle: &[u8]) -> Vec<(usize, usize)> {
        super::match_cols(bytes, &Pattern::exact(needle))
    }

    #[test]
    fn match_cols_handles_wide_chars_tabs_and_overlap() {
        assert_eq!(match_cols(b"ab KEY cd KEY", b"KEY"), vec![(3, 6), (10, 13)]);
        // CJK takes 2 columns
        assert_eq!(match_cols("中文KEY".as_bytes(), b"KEY"), vec![(4, 7)]);
        assert_eq!(match_cols("中文測試中文".as_bytes(), "中文".as_bytes()), vec![(0, 4), (8, 12)]);
        // Tab aligns to 4 columns
        assert_eq!(match_cols(b"a\tKEY", b"KEY"), vec![(4, 7)]);
        // Overlapping matches: take non-overlapping ones, like Notepad++
        assert_eq!(match_cols(b"aaaa", b"aa"), vec![(0, 2), (2, 4)]);
        assert!(match_cols(b"nothing", b"KEY").is_empty());
        // case-insensitive
        assert_eq!(super::match_cols("中Key kEY".as_bytes(), &Pattern::new(b"KEY", false)), vec![(2, 5), (6, 9)]);
    }
}
