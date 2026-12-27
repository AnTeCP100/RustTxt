//! Binary compare view: two hex panes side by side, offset to offset, synchronized scrolling,
//! difference navigation and an overview bar. Read-only.

use crate::i18n::tr;
use crate::trf;
use super::compare_view::{bin_colors, Nav};
use super::hex::{HexCmp, HexView, BPR};
use super::*;
use crate::compare::bindiff::BinDiff;
use std::path::Path;

const HEADER_H: f32 = 26.0;
const GAP_W: f32 = 8.0;
const BAR_W: f32 = 16.0;
/// Overview bar resolution
const SLOTS: usize = 2048;

struct BinPane {
    doc: Doc,
    /// Only its follow / focus requests are used (shared with the text-pane commands)
    view: TextView,
    hex: HexView,
    title: Option<String>,
    rect: Rect,
    /// A file is open (false = empty pane waiting for a file)
    opened: bool,
}

impl BinPane {
    /// Open a file, or an empty pane for None
    fn open(path: Option<&PathBuf>) -> Result<Self, String> {
        let (mut doc, opened) = match path {
            Some(p) => (Doc::open(p).map_err(|e| trf!("{v1}：{e}", v1 = p.display(), e = e))?, true),
            None => {
                let p = Path::new("");
                let mut b = crate::core::buffer::Buffer::from_bytes(p, Vec::new());
                b.wait_index();
                (Doc::from_buffer(b, p), false)
            }
        };
        doc.raw = true;
        doc.search_hex = true;
        doc.read_only = true;
        Ok(BinPane { doc, view: TextView::default(), hex: HexView::default(), title: None, rect: Rect::NOTHING, opened })
    }

    fn label(&self) -> String {
        if !self.opened {
            return tr("（未開啟）").into();
        }
        self.title.clone().unwrap_or_else(|| self.doc.name.clone())
    }
}

/// Overview marks and what they were built from
#[derive(Default)]
struct Overview {
    ranges: usize,
    done: bool,
    slots: Vec<bool>,
}

pub(crate) struct BinCompare {
    panes: [BinPane; 2],
    /// None until both panes have a file
    diff: Option<BinDiff>,
    focus: usize,
    /// Shared first visible row of both panes
    top_row: u64,
    overview: Overview,
}

impl BinCompare {
    /// Two panes; None = empty pane
    pub fn open(paths: &[Option<PathBuf>], match_case: bool) -> Result<Self, String> {
        let [a, b] = paths else { return Err(tr("二進位比對只支援 2 個檔案").into()) };
        let mut panes = [BinPane::open(a.as_ref())?, BinPane::open(b.as_ref())?];
        for p in &mut panes {
            p.doc.match_case = match_case;
        }
        let focus = usize::from(panes[0].opened && !panes[1].opened);
        panes[focus].view.focus = true;
        let diff = match (a, b) {
            (Some(a), Some(b)) => Some(BinDiff::start(a, b).map_err(|e| e.to_string())?),
            _ => None,
        };
        Ok(BinCompare { panes, diff, focus, top_row: 0, overview: Overview::default() })
    }

    pub fn set_titles(&mut self, titles: &[Option<String>]) {
        for (p, t) in self.panes.iter_mut().zip(titles) {
            p.title = t.clone().filter(|t| !t.is_empty());
        }
    }

    /// File of each pane (None = empty)
    pub fn paths(&self) -> Vec<Option<PathBuf>> {
        self.panes.iter().map(|p| p.opened.then(|| p.doc.path.clone())).collect()
    }

    pub fn titles(&self) -> Vec<Option<String>> {
        self.panes.iter().map(|p| p.title.clone()).collect()
    }

    pub fn focused(&mut self) -> (&mut Doc, &mut TextView) {
        let p = &mut self.panes[self.focus];
        (&mut p.doc, &mut p.view)
    }

    pub fn focused_doc(&self) -> &Doc {
        &self.panes[self.focus].doc
    }

    /// Focused pane's cursor is in the ASCII column (copy as text instead of hex)
    pub fn focused_ascii(&self) -> bool {
        self.panes[self.focus].hex.ascii
    }

    pub fn focus_side(&self) -> usize {
        self.focus
    }

    /// Pane under a screen position (last drawn frame, header included)
    pub fn side_at(&self, pos: Pos2) -> Option<usize> {
        (0..2).find(|&s| self.panes[s].rect.x_range().contains(pos.x))
    }

    pub fn pane_rect(&self, s: usize) -> Rect {
        let r = self.panes[s].rect;
        Rect::from_min_max(pos2(r.left(), r.top() - HEADER_H), r.right_bottom())
    }

    pub fn title(&self) -> String {
        trf!("{v1} ↔ {v2}（二進位）", v1 = self.panes[0].label(), v2 = self.panes[1].label())
    }

    /// "左邊" / "右邊" of the first empty pane
    fn empty_side(&self) -> Option<&'static str> {
        (0..2).find(|&s| !self.panes[s].opened).map(|s| [tr("左邊"), tr("右邊")][s])
    }

    pub fn status(&self) -> String {
        let Some(diff) = &self.diff else {
            let side = self.empty_side().unwrap_or(tr("另一邊"));
            return trf!("請開啟{side}的檔案：拖放到該欄，或用「檔案 → 開啟{side2}的檔案…」", side = side, side2 = side);
        };
        let st = diff.state();
        let mut s = if let Some(e) = &st.error {
            trf!("比對失敗：{e}", e = e)
        } else if !st.done {
            let total = diff.len[0].min(diff.len[1]).max(1);
            trf!("比對中 {v1}%，已找到 {v2} 處差異", v1 = format!("{:.0}", st.scanned as f64 * 100.0 / total as f64), v2 = st.ranges.len())
        } else if st.ranges.is_empty() {
            tr("檔案內容完全相同").into()
        } else {
            trf!("差異 {v1} 處，共 {diff_bytes} bytes 不同", v1 = st.ranges.len(), diff_bytes = st.diff_bytes)
        };
        drop(st);
        let [a, b] = [0, 1].map(|i| self.panes[i].doc.buf.len());
        s.push_str(&trf!("   左 {v1}  右 {v2}", v1 = human(a), v2 = human(b)));
        if a != b {
            s.push_str(tr("（大小不同）"));
        }
        s.push_str(&trf!("   位移 0x{v1}", v1 = format!("{:X}", self.panes[self.focus].doc.cursor)));
        s
    }

    /// Select a difference in both panes and scroll to it
    pub fn nav(&mut self, n: Nav) -> Option<String> {
        let Some(diff) = &self.diff else { return Some(tr("請先開啟左右兩個檔案").into()) };
        let st = diff.state();
        let count = st.ranges.len();
        if count == 0 {
            return Some(if st.done { tr("檔案內容完全相同") } else { tr("比對中，尚未找到差異") }.into());
        }
        let d = &self.panes[self.focus].doc;
        let pos = d.selection().map_or(d.cursor, |(s, _)| s);
        let i = match n {
            Nav::First => 0,
            Nav::Last => count - 1,
            Nav::Next => {
                let i = st.ranges.partition_point(|r| r.start <= pos);
                if i >= count {
                    return Some(tr("已經是最後一個差異").into());
                }
                i
            }
            Nav::Prev => {
                let i = st.ranges.partition_point(|r| r.start < pos);
                if i == 0 {
                    return Some(tr("已經是第一個差異").into());
                }
                i - 1
            }
        };
        let r = st.ranges[i].clone();
        let more = if st.done { "" } else { tr("（比對中）") };
        drop(st);
        for p in &mut self.panes {
            let len = p.doc.buf.len();
            p.doc.anchor = (r.start < len).then_some(r.start);
            p.doc.cursor = r.end.min(len);
            p.view.follow = 2;
        }
        Some(trf!("差異 {v1} / {count}{more}", v1 = i + 1, count = count, more = more))
    }

    /// Draw the view; returns a status message if any
    pub fn show(&mut self, ui: &mut egui::Ui, font_size: f32, needle: Option<&Pattern>) -> Option<String> {
        let ctx = ui.ctx().clone();
        let mut msg = String::new();
        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        // Theme fills are partly transparent: lay an opaque base first
        ui.painter().rect_filled(full, 0.0, ui.visuals().panel_fill);
        let [changed, only, row, mark] = bin_colors(ui.visuals().dark_mode);
        let bar = Rect::from_min_max(pos2(full.right() - BAR_W, full.top()), full.right_bottom());
        let w = ((full.width() - BAR_W - GAP_W * 2.0) / 2.0).max(50.0);
        let xs = [full.left(), full.left() + w + GAP_W];
        let scroll_len = self.panes[0].doc.buf.len().max(self.panes[1].doc.buf.len());
        // Shrink the font when a full row does not fit in a pane
        let char_w = ctx.fonts_mut(|f| f.glyph_width(&FontId::monospace(font_size), '0'));
        let need = super::hex::row_width(scroll_len, char_w);
        let font_size = if w < need { (font_size * w / need).floor().max(6.0) } else { font_size };

        // The pane under the pointer (wheel) or with focus (keys) goes first, so the other follows in the same frame
        let driver = ctx.pointer_hover_pos().and_then(|p| self.side_at(p)).unwrap_or(self.focus);
        for s in [driver, 1 - driver] {
            let head = Rect::from_min_size(pos2(xs[s], full.top()), vec2(w, HEADER_H));
            let body = Rect::from_min_max(pos2(xs[s], head.bottom()), pos2(xs[s] + w, full.bottom()));
            self.header(ui, s, head);
            let [p0, p1] = &mut self.panes;
            let (me, other) = if s == 0 { (p0, &*p1) } else { (p1, &*p0) };
            me.rect = body;
            me.hex.top_row = self.top_row;
            let hc = HexCmp { other: &other.doc, scroll_len, changed, only, row };
            let hc = (me.opened && other.opened).then_some(&hc);
            let nd = needle.filter(|_| s == self.focus);
            let active = ui
                .scope_builder(egui::UiBuilder::new().max_rect(body).id_salt(("bin_body", s)), |ui| {
                    me.hex.show(ui, &mut me.doc, font_size, &mut me.view.follow, &mut me.view.focus, &mut msg, nd, hc)
                })
                .inner;
            if !me.opened {
                let side = [tr("左邊"), tr("右邊")][s];
                ui.painter().text(
                    body.center(),
                    Align2::CENTER_CENTER,
                    trf!("把檔案拖放到這一欄\n或用「檔案 → 開啟{side}的檔案…」", side = side),
                    FontId::proportional(15.0),
                    ui.visuals().weak_text_color(),
                );
            }
            if me.hex.top_row != self.top_row {
                self.top_row = me.hex.top_row;
                ctx.request_repaint();
            }
            if active {
                self.focus = s;
            }
        }

        let line_h = ctx.fonts_mut(|f| f.row_height(&FontId::monospace(font_size)));
        let rows = (self.panes[0].rect.height() / line_h).floor().max(1.0) as u64;
        self.overview_bar(ui, bar, mark, scroll_len, rows);
        if self.diff.as_ref().is_some_and(|d| !d.state().done) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        (!msg.is_empty()).then_some(msg)
    }

    fn header(&self, ui: &mut egui::Ui, s: usize, rect: Rect) {
        let p = &self.panes[s];
        let v = ui.visuals();
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, v.panel_fill);
        painter.rect_filled(rect, 0.0, v.faint_bg_color);
        if s == self.focus {
            let line = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 2.0), rect.right_bottom());
            painter.rect_filled(line, 0.0, v.selection.bg_fill);
        }
        let text = format!("{}   {}", p.label(), human(p.doc.buf.len()));
        painter.text(pos2(rect.left() + 8.0, rect.center().y), Align2::LEFT_CENTER, text, FontId::proportional(14.0), v.strong_text_color());
        ui.interact(rect, ui.scope_id().with(("bin_head", s)), Sense::hover()).on_hover_text(p.doc.path.display().to_string());
    }

    /// Difference marks over the whole length, the visible part, click / drag to scroll
    fn overview_bar(&mut self, ui: &mut egui::Ui, bar: Rect, mark: Color32, scroll_len: u64, rows: u64) {
        let total_rows = scroll_len / BPR + 1;
        if self.overview.slots.len() != SLOTS {
            self.overview.slots = vec![false; SLOTS];
        }
        if let Some(diff) = &self.diff {
            let st = diff.state();
            let o = &mut self.overview;
            if o.ranges != st.ranges.len() || o.done != st.done || o.ranges == 0 {
                o.ranges = st.ranges.len();
                o.done = st.done;
                o.slots = vec![false; SLOTS];
                let len = scroll_len.max(1) as u128;
                let slot = |off: u64| ((off as u128 * SLOTS as u128 / len) as usize).min(SLOTS - 1);
                for r in &st.ranges {
                    o.slots[slot(r.start)..=slot(r.end - 1)].iter_mut().for_each(|x| *x = true);
                }
            }
        }
        let resp = ui.interact(bar, ui.scope_id().with("bin_bar"), Sense::click_and_drag());
        if let Some(p) = resp.interact_pointer_pos().filter(|_| resp.is_pointer_button_down_on()) {
            let frac = ((p.y - bar.top()) / bar.height()).clamp(0.0, 1.0) as f64;
            self.top_row = ((frac * total_rows as f64) as u64).saturating_sub(rows / 2).min(total_rows.saturating_sub(rows));
        }
        let v = ui.visuals();
        let painter = ui.painter_at(bar);
        painter.rect_filled(bar, 0.0, v.faint_bg_color);
        let slot_h = bar.height() / SLOTS as f32;
        let mut i = 0;
        while i < SLOTS {
            if !self.overview.slots[i] {
                i += 1;
                continue;
            }
            let start = i;
            while i < SLOTS && self.overview.slots[i] {
                i += 1;
            }
            let y0 = bar.top() + start as f32 * slot_h;
            let y1 = (bar.top() + i as f32 * slot_h).max(y0 + 2.0);
            painter.rect_filled(Rect::from_min_max(pos2(bar.left() + 3.0, y0), pos2(bar.right() - 3.0, y1)), 0.0, mark);
        }
        let y = |r: u64| bar.top() + (r as f32 / total_rows as f32) * bar.height();
        let view = Rect::from_min_max(pos2(bar.left() + 1.0, y(self.top_row)), pos2(bar.right() - 1.0, y(self.top_row + rows).max(y(self.top_row) + 4.0)));
        painter.rect_stroke(view, 2.0, Stroke::new(1.5, v.strong_text_color()), egui::StrokeKind::Inside);
    }
}
