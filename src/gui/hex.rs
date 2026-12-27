//! Binary (hex) view / editing.
//! 16 bytes per row, row = offset / 16, so no line index is needed and any position is reachable right after opening.
//! Hex column on the left, ASCII column on the right, Tab switches; overwrite by default, Insert toggles insert mode.

use crate::i18n::tr;
use crate::trf;
use crate::core::doc::{parse_hex, to_hex, Doc, MAX_CLIPBOARD};
use crate::gui::widgets::HIGHLIGHT;
use crate::core::pattern::Pattern;
use eframe::egui::{self, pos2, vec2, Align2, Event, EventFilter, FontId, ImeEvent, Key, Modifiers, Rect, Sense, Stroke};

/// Bytes per row
pub const BPR: u64 = 16;
const SCROLLBAR_W: f32 = 14.0;
const PAD_X: f32 = 6.0;

#[derive(Default)]
pub struct HexView {
    /// Row number of the first visible row
    pub top_row: u64,
    /// 0 = next input is the high nibble, 1 = low nibble
    nibble: u8,
    /// Focus is in the ASCII column
    pub ascii: bool,
    /// Insert mode (default is overwrite)
    pub insert: bool,
    wheel_acc: f32,
}

/// Binary compare: the other file and difference colors
pub struct HexCmp<'a> {
    pub other: &'a Doc,
    /// Scroll range and offset width follow the longer file
    pub scroll_len: u64,
    /// Byte differs from the other file
    pub changed: egui::Color32,
    /// Byte exists in this file only
    pub only: egui::Color32,
    /// Row containing a difference
    pub row: egui::Color32,
}

/// Column positions of each field (in monospace cells)
struct Layout {
    off_digits: usize,
}

impl Layout {
    fn new(len: u64) -> Self {
        let digits = format!("{:X}", len.max(1)).len().max(8);
        Layout { off_digits: digits }
    }
    fn hex_col(&self, i: usize) -> usize {
        self.off_digits + 2 + i * 3 + usize::from(i >= 8)
    }
    fn ascii_col(&self, i: usize) -> usize {
        self.hex_col(16) + 1 + i
    }
}

/// Width needed to show a full row (offset, hex, ASCII, scrollbar) for a file of len bytes
pub fn row_width(len: u64, char_w: f32) -> f32 {
    (Layout::new(len).ascii_col(16) + 1) as f32 * char_w + 2.0 * PAD_X + SCROLLBAR_W
}

/// Copy selection: hex column copies "4A 6F 68", ASCII column copies text
pub fn copy_text(d: &Doc, ascii: bool) -> Option<Result<String, String>> {
    let limit = if ascii { MAX_CLIPBOARD } else { MAX_CLIPBOARD / 3 };
    d.selected_bytes(limit)
        .map(|r| r.map(|b| if ascii { String::from_utf8_lossy(&b).into_owned() } else { to_hex(&b) }))
}

impl HexView {
    /// Called when entering binary mode: bring the cursor row into view
    pub fn reset(&mut self, d: &Doc) {
        self.nibble = 0;
        self.top_row = (d.cursor / BPR).saturating_sub(4);
    }

    pub fn status(&self, d: &Doc) -> String {
        let val = d.buf.byte_at(d.cursor).map_or("EOF".to_string(), |b| format!("0x{b:02X} ({b})"));
        trf!(
            "位移 0x{hex} ({dec})   值 {val}   {mode}   {col}",
            hex = format!("{:X}", d.cursor),
            dec = d.cursor,
            val = val,
            mode = if self.insert { tr("插入") } else { tr("覆寫") },
            col = if self.ascii { tr("ASCII 欄") } else { tr("HEX 欄") }
        )
    }

    /// Write a byte (overwrite / insert mode)
    fn write(&mut self, d: &mut Doc, bytes: &[u8]) {
        if self.insert {
            d.insert(bytes);
        } else {
            d.overwrite(bytes, true);
        }
        self.nibble = 0;
    }

    /// Type one nibble in the hex column
    fn nibble_input(&mut self, d: &mut Doc, v: u8) {
        if self.nibble == 0 {
            if self.insert || d.cursor >= d.buf.len() {
                if self.insert {
                    d.insert(&[v << 4]);
                    d.cursor -= 1;
                } else {
                    d.overwrite(&[v << 4], false);
                }
            } else {
                if let Some((s, _)) = d.selection() {
                    d.set_cursor(s, false);
                }
                let cur = d.buf.byte_at(d.cursor).unwrap_or(0);
                d.overwrite(&[v << 4 | (cur & 0x0F)], false);
            }
            self.nibble = 1;
        } else {
            let cur = d.buf.byte_at(d.cursor).unwrap_or(0);
            d.overwrite(&[(cur & 0xF0) | v], true);
            self.nibble = 0;
        }
    }

    /// Returns true if the cursor or content changed
    fn handle_key(&mut self, d: &mut Doc, key: Key, m: Modifiers, rows: usize) -> bool {
        let (shift, cmd) = (m.shift, m.command);
        let len = d.buf.len();
        let c = d.cursor;
        let page = BPR * rows.saturating_sub(1).max(1) as u64;
        match key {
            Key::ArrowLeft => match d.selection() {
                Some((s, _)) if !shift => d.set_cursor(s, false),
                _ => d.set_cursor(c.saturating_sub(1), shift),
            },
            Key::ArrowRight => match d.selection() {
                Some((_, e)) if !shift => d.set_cursor(e, false),
                _ => d.set_cursor(c + 1, shift),
            },
            Key::ArrowUp => d.set_cursor(if c >= BPR { c - BPR } else { c }, shift),
            Key::ArrowDown => d.set_cursor(if c + BPR <= len { c + BPR } else { c }, shift),
            Key::PageUp => {
                d.set_cursor(c.saturating_sub(page) / BPR * BPR + c % BPR, shift);
                self.top_row = self.top_row.saturating_sub(page / BPR);
            }
            Key::PageDown => {
                d.set_cursor((c + page).min(len), shift);
                self.top_row += page / BPR;
            }
            Key::Home if cmd => d.set_cursor(0, shift),
            Key::End if cmd => d.set_cursor(len, shift),
            Key::Home => d.set_cursor(c / BPR * BPR, shift),
            Key::End => d.set_cursor((c / BPR * BPR + BPR - 1).min(len), shift),
            Key::Tab if !cmd => self.ascii = !self.ascii,
            Key::Insert => self.insert = !self.insert,
            Key::Backspace => d.backspace(),
            Key::Delete => d.delete_forward(),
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
            Key::Escape => d.anchor = None,
            // Keys that also produce text (hex digits) must not reset the nibble
            _ => return false,
        }
        if key != Key::Insert {
            self.nibble = 0;
        }
        true
    }

    /// Draw and handle input; returns true if focused or pressed this frame
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        d: &mut Doc,
        font_size: f32,
        follow: &mut u8,
        focus_editor: &mut bool,
        msg: &mut String,
        highlight: Option<&Pattern>,
        cmp: Option<&HexCmp>,
    ) -> bool {
        let rect = ui.available_rect_before_wrap();
        let resp = ui.allocate_rect(rect, Sense::click_and_drag());
        let id = resp.id;
        let ctx = ui.ctx().clone();
        let painter = ui.painter_at(rect);
        let visuals = ui.visuals().clone();
        painter.rect_filled(rect, 0.0, visuals.extreme_bg_color);

        let font = FontId::monospace(font_size);
        let (char_w, line_h) = ctx.fonts_mut(|f| (f.glyph_width(&font, '0'), f.row_height(&font)));
        let sb_rect = Rect::from_min_max(pos2(rect.right() - SCROLLBAR_W, rect.top()), rect.right_bottom());
        let rows = ((rect.height() / line_h).floor() as usize).max(1);

        // ---- focus ----
        if resp.clicked() || resp.drag_started() || std::mem::take(focus_editor) {
            resp.request_focus();
        }
        ctx.memory_mut(|m| {
            m.set_focus_lock_filter(id, EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: false })
        });
        let focused = resp.has_focus();

        // ---- keyboard / text input ----
        if focused {
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                match ev {
                    Event::Text(t) | Event::Ime(ImeEvent::Commit(t)) if !t.is_empty() => {
                        if self.ascii {
                            self.write(d, t.as_bytes());
                        } else {
                            for ch in t.chars() {
                                if let Some(v) = ch.to_digit(16) {
                                    self.nibble_input(d, v as u8);
                                }
                            }
                        }
                        *follow = 1;
                    }
                    Event::Paste(t) => {
                        let bytes = if self.ascii { Ok(t.into_bytes()) } else { parse_hex(&t) };
                        match bytes {
                            Ok(b) => {
                                self.write(d, &b);
                                d.break_undo_group();
                                *follow = 1;
                            }
                            Err(e) => *msg = trf!("無法貼上：{e}", e = e),
                        }
                    }
                    Event::Copy | Event::Cut => match copy_text(d, self.ascii) {
                        Some(Ok(s)) => {
                            ctx.copy_text(s);
                            if ev == Event::Cut {
                                d.delete_selection();
                                *follow = 1;
                            }
                        }
                        Some(Err(m)) => *msg = m,
                        None => {}
                    },
                    Event::Key { key, pressed: true, modifiers, .. } => {
                        if self.handle_key(d, key, modifiers, rows) {
                            *follow = 1;
                        }
                    }
                    _ => {}
                }
            }
        }

        let len = d.buf.len();
        let vlen = cmp.map_or(len, |c| c.scroll_len.max(len));
        let total_rows = vlen / BPR + 1;
        let max_top = total_rows.saturating_sub(rows as u64);
        let lay = Layout::new(vlen);

        // ---- mouse wheel ----
        if resp.hovered() {
            let dy = ctx.input(|i| i.smooth_scroll_delta.y);
            if dy != 0.0 {
                self.wheel_acc -= dy / line_h;
                let n = self.wheel_acc.trunc();
                if n != 0.0 {
                    self.top_row = (self.top_row as i64 + n as i64).max(0) as u64;
                    self.wheel_acc -= n;
                }
            }
        }

        // ---- scrollbar ----
        let track_h = sb_rect.height();
        // max/min, not clamp: clamp panics when the view is shorter than 24 px
        let thumb_h = (track_h * rows as f32 / total_rows as f32).max(24.0).min(track_h);
        let sb_resp = ui.interact(sb_rect, id.with("hex_scrollbar"), Sense::click_and_drag());
        if sb_resp.is_pointer_button_down_on() {
            if let Some(p) = sb_resp.interact_pointer_pos() {
                let frac = ((p.y - sb_rect.top() - thumb_h / 2.0) / (track_h - thumb_h).max(1.0)).clamp(0.0, 1.0);
                self.top_row = (frac as f64 * max_top as f64).round() as u64;
            }
        }

        // ---- mouse click / drag selection ----
        let x0 = rect.left() + PAD_X;
        let on_sb = ctx.input(|i| i.pointer.press_origin()).is_some_and(|p| sb_rect.contains(p));
        let pressed_here = resp.is_pointer_button_down_on() || sb_resp.is_pointer_button_down_on();
        if !on_sb && (resp.is_pointer_button_down_on() || resp.drag_started()) {
            if let Some(p) = resp.interact_pointer_pos() {
                let pressed = ctx.input(|i| i.pointer.primary_pressed());
                let shift = ctx.input(|i| i.modifiers.shift);
                if !pressed && p.y < rect.top() {
                    self.top_row = self.top_row.saturating_sub(1);
                    ctx.request_repaint();
                } else if !pressed && p.y > rect.bottom() {
                    self.top_row += 1;
                    ctx.request_repaint();
                }
                let col = ((p.x - x0) / char_w).max(0.0) as usize;
                let in_ascii = col + 1 >= lay.ascii_col(0);
                if pressed {
                    self.ascii = in_ascii;
                    self.nibble = 0;
                }
                let i = if in_ascii {
                    col.saturating_sub(lay.ascii_col(0)).min(15)
                } else {
                    (0..16).find(|&i| col < lay.hex_col(i) + 3).unwrap_or(15)
                };
                let row = self.top_row as i64 + ((p.y - rect.top()) / line_h).floor() as i64;
                let off = ((row.max(0) as u64) * BPR + i as u64).min(len);
                let extend = !pressed || shift;
                // When dragging forward, include the byte under the mouse
                let anchor = d.anchor.unwrap_or(d.cursor);
                let pos = if extend && off >= anchor { (off + 1).min(len) } else { off };
                d.set_cursor(pos, extend);
                d.break_undo_group();
                *follow = 1;
            }
        }

        // ---- keep the cursor visible ----
        let crow = d.cursor / BPR;
        match std::mem::take(follow) {
            0 => {}
            2 => {
                if crow < self.top_row || crow >= self.top_row + rows as u64 {
                    self.top_row = crow.saturating_sub(rows as u64 / 3);
                }
            }
            _ => {
                if crow < self.top_row {
                    self.top_row = crow;
                } else if crow >= self.top_row + rows as u64 {
                    self.top_row = crow + 1 - rows as u64;
                }
            }
        }
        self.top_row = self.top_row.min(max_top);

        // ---- drawing ----
        let text_color = visuals.text_color();
        let weak = visuals.weak_text_color();
        let sel_color = visuals.selection.bg_fill;
        let caret_color = visuals.text_cursor.stroke.color;
        let col_x = |col: usize| x0 + col as f32 * char_w;
        let sel = d.selection();
        let in_sel = |o: u64| sel.is_some_and(|(s, e)| o >= s && o < e);

        // Offset column background and separator
        painter.rect_filled(
            Rect::from_min_max(rect.left_top(), pos2(col_x(lay.off_digits) + char_w, rect.bottom())),
            0.0,
            visuals.faint_bg_color,
        );
        let sep_x = col_x(lay.ascii_col(0)) - char_w / 2.0;
        painter.line_segment([pos2(sep_x, rect.top()), pos2(sep_x, rect.bottom())], Stroke::new(1.0, visuals.faint_bg_color));

        let first = self.top_row * BPR;
        let block = d.buf.read(first, first + rows as u64 * BPR);
        // Binary compare: the other file's bytes at the same offsets
        let other = cmp.map(|c| c.other.buf.read(first, first + rows as u64 * BPR));
        let differs = |k: usize| other.as_ref().is_some_and(|o| o.get(k).is_none_or(|&x| x != block[k]));
        // Search highlight: mark every byte of matches within the visible range
        let mut marks = vec![false; block.len()];
        if let Some(nd) = highlight.filter(|n| !n.is_empty()) {
            for m in nd.find_iter(&block) {
                marks[m..m + nd.len()].iter_mut().for_each(|x| *x = true);
            }
        }
        for r in 0..rows {
            let base = first + r as u64 * BPR;
            if base > len || (base == len && len % BPR != 0) {
                break;
            }
            let y = rect.top() + r as f32 * line_h;
            let is_crow = base / BPR == crow;
            let lo = r * BPR as usize;
            let bytes = &block[lo.min(block.len())..(lo + BPR as usize).min(block.len())];
            let row_rect = Rect::from_min_max(pos2(col_x(lay.off_digits) + char_w, y), pos2(sb_rect.left(), y + line_h));
            if let Some(c) = cmp.filter(|_| (0..bytes.len()).any(|i| differs(lo + i))) {
                painter.rect_filled(row_rect, 0.0, c.row);
            } else if is_crow {
                painter.rect_filled(row_rect, 0.0, visuals.faint_bg_color);
            }
            painter.text(
                pos2(x0, y),
                Align2::LEFT_TOP,
                format!("{:0w$X}", base, w = lay.off_digits),
                font.clone(),
                if is_crow { text_color } else { weak },
            );
            for (i, &b) in bytes.iter().enumerate() {
                let o = base + i as u64;
                let hx = col_x(lay.hex_col(i));
                let ax = col_x(lay.ascii_col(i));
                if let Some(c) = cmp.filter(|_| differs(lo + i)) {
                    let only = other.as_ref().is_some_and(|o| lo + i >= o.len());
                    let bg = if only { c.only } else { c.changed };
                    let w = if i < 15 && i + 1 < bytes.len() && differs(lo + i + 1) { (lay.hex_col(i + 1) - lay.hex_col(i)) as f32 } else { 2.0 };
                    painter.rect_filled(Rect::from_min_size(pos2(hx, y), vec2(w * char_w, line_h)), 0.0, bg);
                    painter.rect_filled(Rect::from_min_size(pos2(ax, y), vec2(char_w, line_h)), 0.0, bg);
                }
                if marks[lo + i] {
                    let w = if i < 15 && marks.get(lo + i + 1) == Some(&true) {
                        (lay.hex_col(i + 1) - lay.hex_col(i)) as f32
                    } else {
                        2.0
                    };
                    painter.rect_filled(Rect::from_min_size(pos2(hx, y), vec2(w * char_w, line_h)), 0.0, HIGHLIGHT);
                    painter.rect_filled(Rect::from_min_size(pos2(ax, y), vec2(char_w, line_h)), 0.0, HIGHLIGHT);
                }
                if in_sel(o) {
                    // Join with the next selected byte so the selection looks continuous
                    let w = if i < 15 && in_sel(o + 1) { (lay.hex_col(i + 1) - lay.hex_col(i)) as f32 } else { 2.0 };
                    painter.rect_filled(Rect::from_min_size(pos2(hx, y), vec2(w * char_w, line_h)), 0.0, sel_color);
                    painter.rect_filled(Rect::from_min_size(pos2(ax, y), vec2(char_w, line_h)), 0.0, sel_color);
                }
                let color = if b == 0 { weak } else { text_color };
                painter.text(pos2(hx, y), Align2::LEFT_TOP, format!("{b:02X}"), font.clone(), color);
                let (ch, ac) = if (0x20..0x7F).contains(&b) { (b as char, text_color) } else { ('.', weak) };
                painter.text(pos2(ax, y), Align2::LEFT_TOP, ch.to_string(), font.clone(), ac);
            }
        }

        // Cursor: solid in the active column, outline in the other
        if crow >= self.top_row && crow < self.top_row + rows as u64 {
            let i = (d.cursor % BPR) as usize;
            let y = rect.top() + (crow - self.top_row) as f32 * line_h;
            let hex_cell = Rect::from_min_size(pos2(col_x(lay.hex_col(i)), y), vec2(2.0 * char_w, line_h));
            let ascii_cell = Rect::from_min_size(pos2(col_x(lay.ascii_col(i)), y), vec2(char_w, line_h));
            let (active, other) = if self.ascii { (ascii_cell, hex_cell) } else { (hex_cell, ascii_cell) };
            painter.rect_stroke(other, 0.0, Stroke::new(1.0, weak), egui::StrokeKind::Inside);
            if focused {
                let caret = if self.insert {
                    Rect::from_min_size(active.min, vec2(2.0, line_h))
                } else if self.ascii {
                    Rect::from_min_size(pos2(active.left(), active.bottom() - 2.0), vec2(char_w, 2.0))
                } else {
                    let nx = active.left() + self.nibble as f32 * char_w;
                    Rect::from_min_size(pos2(nx, active.bottom() - 2.0), vec2(char_w, 2.0))
                };
                painter.rect_filled(caret, 0.0, caret_color);
            }
        }

        // Scrollbar appearance
        painter.rect_filled(sb_rect, 0.0, visuals.faint_bg_color);
        if max_top > 0 {
            let frac = self.top_row as f32 / max_top as f32;
            let y = sb_rect.top() + frac * (track_h - thumb_h);
            let thumb = Rect::from_min_size(pos2(sb_rect.left() + 3.0, y), vec2(SCROLLBAR_W - 6.0, thumb_h));
            let c = if sb_resp.hovered() || sb_resp.dragged() { visuals.widgets.hovered.bg_fill } else { visuals.widgets.inactive.bg_fill };
            painter.rect_filled(thumb, 4.0, c);
        }
        focused || pressed_here
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::Buffer;
    use std::path::Path;

    fn doc(bytes: &[u8]) -> Doc {
        let p = Path::new("t.bin");
        let mut b = Buffer::from_bytes(p, bytes.to_vec());
        b.wait_index();
        Doc::from_buffer(b, p)
    }

    /// A typed digit arrives as a key event, then a text event
    fn type_hex(h: &mut HexView, d: &mut Doc, ch: char, key: Key) {
        h.handle_key(d, key, Modifiers::NONE, 20);
        h.nibble_input(d, ch.to_digit(16).unwrap() as u8);
    }

    #[test]
    fn two_digits_write_one_byte() {
        let mut d = doc(&[0x00, 0x11, 0x22]);
        let mut h = HexView::default();
        type_hex(&mut h, &mut d, 'A', Key::A);
        type_hex(&mut h, &mut d, '7', Key::Num7);
        type_hex(&mut h, &mut d, 'F', Key::F);
        type_hex(&mut h, &mut d, '3', Key::Num3);
        assert_eq!(d.buf.read(0, 3), vec![0xA7, 0xF3, 0x22]);
        assert_eq!(d.cursor, 2);
        // A movement key starts the next byte at the high nibble
        type_hex(&mut h, &mut d, 'B', Key::B);
        h.handle_key(&mut d, Key::ArrowRight, Modifiers::NONE, 20);
        assert_eq!(h.nibble, 0);
    }
}
