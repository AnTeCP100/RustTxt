//! Find-all panel: resizable panel at the bottom of the window.
//! Background search (search::Job), results appear while searching, click to jump, continue with next / previous batch.

use crate::i18n::tr;
use crate::trf;
use crate::core::doc::{parse_hex, to_hex};
use crate::core::textdoc::TextDoc;
use crate::gui::widgets::close_button;
use crate::core::pattern::Pattern;
use crate::core::search::{self, Batch, Dir, Hit, Job};
use eframe::egui::{self, text::LayoutJob, text::TextWrapping, FontId, Key, TextFormat};
use std::borrow::Cow;

/// Max bytes read after a match in the result list
const SNIPPET: u64 = 400;

/// Kind of running search: new search, or continuation (forward / backward)
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    New(Dir),
    MoreAfter,
    MoreBefore,
}

/// Parameters of the last new search, for "search again"
#[derive(Clone)]
struct LastQuery {
    needle: Pattern,
    /// Query text and hex flag (for editor highlight / F3)
    text: String,
    hex: bool,
    match_case: bool,
    /// Start field text (line number or offset); empty means the cursor position was used
    start_text: String,
    /// Start offset actually used
    start: u64,
    dir: Dir,
    lines: usize,
    hex_mode: bool,
}

/// Requests from the panel to App
pub enum Action {
    /// Select [at, at+len) and scroll to it
    Jump { at: u64, len: u64 },
    /// A new search started: make it the current search string (editor highlight, F3)
    SetSearch { text: String, hex: bool, match_case: bool },
}

pub struct FindAll {
    pub open: bool,
    query: String,
    hex: bool,
    /// Match case (default insensitive; hex is always exact)
    match_case: bool,
    /// Start: line number (1-based) in text mode, offset in binary mode; empty = cursor position
    start: String,
    dir: Dir,
    lines: usize,
    job: Option<(Job, Kind)>,
    /// (lines found, partial results); not copied again if the count is unchanged
    partial: (usize, Vec<Hit>),
    results: Vec<Hit>,
    /// Query of the current results (later edits to the field do not affect "continue")
    needle: Pattern,
    next_after: Option<u64>,
    next_before: Option<u64>,
    version: u64,
    /// Current results were searched in binary mode (list shows offsets instead of line numbers)
    result_hex: bool,
    status: String,
    selected: Option<usize>,
    focus_query: bool,
    last: Option<LastQuery>,
    /// Results come from different document versions (document edited between batches)
    mixed: bool,
    /// A new search started this frame; App must make it the current search string
    announce: Option<(String, bool, bool)>,
}

impl Default for FindAll {
    fn default() -> Self {
        FindAll {
            open: false,
            query: String::new(),
            hex: false,
            match_case: false,
            start: String::new(),
            dir: Dir::After,
            lines: search::DEFAULT_LINES,
            job: None,
            partial: (0, Vec::new()),
            results: Vec::new(),
            needle: Pattern::exact(b""),
            next_after: None,
            next_before: None,
            version: 0,
            result_hex: false,
            status: String::new(),
            selected: None,
            focus_query: false,
            last: None,
            mixed: false,
            announce: None,
        }
    }
}

impl FindAll {
    /// Open the panel: query defaults to the selection (or last search), start defaults to the cursor line
    pub fn open_with<D: TextDoc + ?Sized>(&mut self, d: &D, hex_mode: bool) {
        self.open = true;
        self.focus_query = true;
        self.hex = d.search_hex();
        self.match_case = d.match_case();
        let sel = if self.hex {
            d.selected_bytes(300).and_then(Result::ok).map(|b| to_hex(&b))
        } else {
            d.selected_text().and_then(Result::ok).filter(|s| !s.contains('\n') && s.len() < 1000)
        };
        if let Some(s) = sel {
            self.query = s;
        } else if self.query.is_empty() {
            self.query = d.last_search().to_string();
        }
        self.start = cursor_start(d, hex_mode);
    }

    /// Stop the running search (releases snapshot and mmap); returns true if one was stopped
    pub fn stop(&mut self) -> bool {
        match self.job.take() {
            Some((mut j, kind)) => {
                if let Some(b) = j.cancel_and_wait() {
                    self.merge(b, kind);
                }
                true
            }
            None => false,
        }
    }

    fn begin<D: TextDoc + ?Sized>(&mut self, d: &D, kind: Kind, hex_mode: bool) {
        if self.job.is_some() {
            return;
        }
        let start = match kind {
            Kind::New(_) => {
                let needle = if self.hex {
                    parse_hex(&self.query).map(|b| Pattern::exact(&b))
                } else {
                    Ok(Pattern::new(self.query.as_bytes(), self.match_case))
                };
                match needle {
                    Ok(n) if !n.is_empty() => self.needle = n,
                    Ok(_) => {
                        self.status = tr("請輸入搜尋字串").into();
                        return;
                    }
                    Err(e) => {
                        self.status = e;
                        return;
                    }
                }
                match parse_start(d, &self.start, hex_mode) {
                    Ok(s) => {
                        self.announce = Some((self.query.clone(), self.hex, self.match_case));
                        self.last = Some(LastQuery {
                            needle: self.needle.clone(),
                            text: self.query.clone(),
                            hex: self.hex,
                            match_case: self.match_case,
                            start_text: self.start.trim().to_string(),
                            start: s,
                            dir: self.dir,
                            lines: self.lines,
                            hex_mode,
                        });
                        s
                    }
                    Err(e) => {
                        self.status = e;
                        return;
                    }
                }
            }
            Kind::MoreAfter => match self.next_after {
                Some(s) => s,
                None => return,
            },
            Kind::MoreBefore => match self.next_before {
                Some(s) => s,
                None => return,
            },
        };
        if let Kind::New(_) = kind {
            self.result_hex = hex_mode;
        }
        let (dir, lines) = match kind {
            Kind::New(x) => (x, self.lines),
            Kind::MoreAfter => (Dir::After, self.lines),
            Kind::MoreBefore => (Dir::Before, self.lines),
        };
        self.spawn(d, kind, start, dir, lines);
    }

    fn spawn<D: TextDoc + ?Sized>(&mut self, d: &D, kind: Kind, start: u64, dir: Dir, lines: usize) {
        if let Kind::New(_) = kind {
            self.results.clear();
            self.next_after = None;
            self.next_before = None;
            self.selected = None;
            self.mixed = false;
        }
        self.partial = (0, Vec::new());
        self.status.clear();
        self.job = Some((d.spawn_search(self.needle.clone(), start, dir, lines), kind));
    }

    /// Whether results may be stale: the document was edited after the search
    fn is_stale<D: TextDoc + ?Sized>(&self, d: &D) -> bool {
        self.job.is_none() && !self.results.is_empty() && (self.mixed || d.version() != self.version)
    }

    /// Re-run the last search. If the start was a typed line number, recompute its position from current content
    fn rerun<D: TextDoc + ?Sized>(&mut self, d: &D) {
        if self.job.is_some() {
            return;
        }
        let Some(q) = self.last.clone() else { return };
        let start = if q.start_text.is_empty() {
            q.start.min(d.len())
        } else {
            match parse_start(d, &q.start_text, q.hex_mode) {
                Ok(s) => s,
                Err(e) => {
                    self.status = e;
                    return;
                }
            }
        };
        self.needle = q.needle;
        self.result_hex = q.hex_mode;
        self.announce = Some((q.text, q.hex, q.match_case));
        self.spawn(d, Kind::New(q.dir), start, q.dir, q.lines);
    }

    /// Merge results when the background job finishes
    fn poll(&mut self) {
        let done = match self.job.as_mut() {
            Some((j, kind)) => j.poll().map(|b| (b, *kind)),
            None => None,
        };
        if let Some((b, kind)) = done {
            self.job = None;
            self.merge(b, kind);
        }
    }

    fn merge(&mut self, b: Batch, kind: Kind) {
        let n = b.hits.len();
        let cancelled = b.cancelled;
        let (first, last) = (b.hits.first().map(|h| h.line_start), b.hits.last().map(|h| h.line_end + 1));
        // Document edited between batches: results mix different versions
        if !matches!(kind, Kind::New(_)) && b.version != self.version {
            self.mixed = true;
        }
        match kind {
            Kind::New(dir) => {
                self.results = b.hits;
                self.next_after = b.next_after;
                self.next_before = b.next_before;
                if cancelled {
                    // Unknown whether more results exist after a cancel: allow continuing from what was found
                    self.next_after = if dir != Dir::Before { last } else { None };
                    self.next_before = if dir != Dir::After { first } else { None };
                }
            }
            Kind::MoreAfter => {
                self.results.extend(b.hits);
                self.next_after = if cancelled { last.or(self.next_after) } else { b.next_after };
            }
            Kind::MoreBefore => {
                let mut v = b.hits;
                v.append(&mut self.results);
                self.results = v;
                self.next_before = if cancelled { first.or(self.next_before) } else { b.next_before };
                // n rows inserted before: shift the selected index
                self.selected = self.selected.map(|s| s + n);
            }
        }
        self.version = b.version;
        let mut s = trf!("找到 {v1} 行", v1 = self.results.len());
        if cancelled {
            s.push_str(tr("（已取消）"));
        }
        match (self.next_before.is_some(), self.next_after.is_some()) {
            (false, false) => s.push_str(tr("，已全部列出")),
            (true, false) => s.push_str(tr("，前面還有")),
            (false, true) => s.push_str(tr("，後面還有")),
            (true, true) => s.push_str(tr("，前後都還有")),
        }
        self.status = s;
    }

    /// Rows to display: while running, merge partial results into existing ones
    fn rows(&mut self) -> Cow<'_, [Hit]> {
        let Some((job, kind)) = &self.job else { return Cow::Borrowed(&self.results) };
        let n = job.found_count();
        if n != self.partial.0 {
            self.partial = (n, job.partial());
        }
        let part = &self.partial.1;
        Cow::Owned(match kind {
            Kind::New(_) => part.clone(),
            Kind::MoreAfter => self.results.iter().chain(part).cloned().collect(),
            Kind::MoreBefore => part.iter().chain(&self.results).cloned().collect(),
        })
    }

    pub fn show<D: TextDoc + ?Sized>(&mut self, ui: &mut egui::Ui, d: &D, hex_mode: bool) -> Option<Action> {
        self.poll();
        let mut action = None;
        let running = self.job.is_some();

        // ---- row 1: search parameters ----
        ui.horizontal(|ui| {
            ui.label(tr("搜尋全部:"));
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .desired_width(220.0)
                    .hint_text(if self.hex { tr("例如 FF D8 FF") } else { tr("關鍵字") }),
            );
            if std::mem::take(&mut self.focus_query) {
                r.request_focus();
            }
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if enter {
                super::widgets::consume_enter(ui);
            }
            ui.checkbox(&mut self.hex, tr("十六進位")).on_hover_text(tr("以位元組搜尋"));
            ui.add_enabled(!self.hex, egui::Checkbox::new(&mut self.match_case, tr("大小寫需一致")))
                .on_hover_text(tr("不勾選時英文字母不分大小寫"))
                .on_disabled_hover_text(tr("十六進位搜尋一律完全相同"));
            ui.separator();
            ui.label(tr("起點:"));
            ui.add(
                egui::TextEdit::singleline(&mut self.start)
                    .desired_width(90.0)
                    .hint_text(if hex_mode { tr("游標位移") } else { tr("游標所在行") }),
            )
            .on_hover_text(if hex_mode {
                tr("位移：十進位或 0x 開頭的十六進位；留空 = 游標位置")
            } else {
                tr("行號（1 起算）；留空 = 游標所在行")
            });
            if ui
                .button(tr("目前位置"))
                .on_hover_text(if hex_mode { tr("把起點設為游標所在位移") } else { tr("把起點設為游標所在行") })
                .clicked()
            {
                self.start = cursor_start(d, hex_mode);
            }
            ui.radio_value(&mut self.dir, Dir::After, tr("之後"));
            ui.radio_value(&mut self.dir, Dir::Before, tr("之前"));
            ui.radio_value(&mut self.dir, Dir::Around, tr("前後各半"));
            ui.separator();
            ui.label(tr("行數:"));
            ui.add(egui::DragValue::new(&mut self.lines).range(search::MIN_LINES..=search::MAX_LINES).speed(5));
            ui.separator();
            if running {
                if ui.button(tr("取消")).clicked() {
                    if let Some((j, _)) = &self.job {
                        j.cancel();
                    }
                }
            } else if ui.button(tr("搜尋")).clicked() || enter {
                self.begin(d, Kind::New(self.dir), hex_mode);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if close_button(ui).on_hover_text(tr("關閉搜尋全部")).clicked() {
                    self.open = false;
                    self.stop();
                }
            });
        });

        // ---- row 2: continue buttons, progress / status ----
        ui.horizontal(|ui| {
            let can = !running;
            if ui
                .add_enabled(can && self.next_before.is_some(), egui::Button::new(trf!("▲ 往前找 {lines} 行", lines = self.lines)))
                .clicked()
            {
                self.begin(d, Kind::MoreBefore, hex_mode);
            }
            if ui
                .add_enabled(can && self.next_after.is_some(), egui::Button::new(trf!("▼ 繼續找 {lines} 行", lines = self.lines)))
                .clicked()
            {
                self.begin(d, Kind::MoreAfter, hex_mode);
            }
            ui.separator();
            if let Some((j, _)) = &self.job {
                ui.add(
                    egui::ProgressBar::new(j.progress())
                        .desired_width(240.0)
                        .text(trf!("搜尋中… 已找到 {v1} 行", v1 = j.found_count())),
                );
            } else {
                ui.label(&self.status);
            }
        });
        // ---- stale results notice ----
        if self.is_stale(d) {
            ui.horizontal(|ui| {
                ui.colored_label(ui.visuals().warn_fg_color, tr("注意：文件在搜尋後已修改，結果的位置可能不正確"));
                if ui.button(tr("重新搜尋")).on_hover_text(tr("用上次的搜尋條件重新搜尋")).clicked() {
                    self.rerun(d);
                }
            });
        }
        ui.separator();

        // ---- result list (draws only visible rows) ----
        let font = FontId::monospace(13.0);
        let row_h = ui.fonts_mut(|f| f.row_height(&font)) + 4.0;
        let needle = self.needle.clone();
        let result_hex = self.result_hex;
        let doc_ver = d.version();
        let selected = self.selected;
        let visuals = ui.visuals().clone();
        let rows = self.rows().into_owned();
        // Line number column width: results are sorted, so the last row has the largest number / offset
        let label_w = rows.last().map_or(1, |h| label_of(d, h, result_hex, doc_ver, self.version).len());
        egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, row_h, rows.len(), |ui, range| {
            for i in range {
                let h = &rows[i];
                let label = format!("{:>w$}  ", label_of(d, h, result_hex, doc_ver, self.version), w = label_w);
                let mut job = row_job(d, h, &needle, &label, result_hex, &font, &visuals);
                job.wrap = TextWrapping {
                    max_width: ui.available_width(),
                    max_rows: 1,
                    break_anywhere: true,
                    overflow_character: Some('…'),
                };
                let r = ui.selectable_label(selected == Some(i), job);
                if r.clicked() {
                    self.selected = Some(i);
                    action = Some(Action::Jump { at: h.first, len: needle.len() as u64 });
                }
            }
        });
        if running {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
        if action.is_none() {
            if let Some((text, hex, match_case)) = self.announce.take() {
                action = Some(Action::SetSearch { text, hex, match_case });
            }
        }
        action
    }
}

/// Parse the start: line number (1-based) in text mode, offset (decimal or 0x) in binary mode; empty = cursor position
fn parse_start<D: TextDoc + ?Sized>(d: &D, text: &str, hex_mode: bool) -> Result<u64, String> {
    let s = text.trim();
    if s.is_empty() {
        return Ok(d.cursor());
    }
    if hex_mode {
        let v = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            Some(h) => u64::from_str_radix(h, 16),
            None => s.parse(),
        };
        return v.map(|o| o.min(d.len())).map_err(|_| tr("起點位移格式錯誤（十進位或 0x 開頭的十六進位）").to_string());
    }
    let n: u64 = s.parse().map_err(|_| tr("起點行號格式錯誤").to_string())?;
    d.offset_of_line(n.saturating_sub(1))
        .ok_or_else(|| tr("行索引建立中，請稍候，或把起點留空以使用游標位置").to_string())
}

/// Cursor position as start text: line number (1-based) in text mode, 0x offset in binary mode.
/// Empty while the line index is not ready (= search uses the cursor position)
fn cursor_start<D: TextDoc + ?Sized>(d: &D, hex_mode: bool) -> String {
    if hex_mode {
        format!("0x{:X}", d.cursor())
    } else {
        d.line_of(d.cursor()).map_or(String::new(), |l| (l + 1).to_string())
    }
}

/// Left label of a row: line number (1-based) in text mode, match offset in binary mode
fn label_of<D: TextDoc + ?Sized>(d: &D, h: &Hit, result_hex: bool, doc_ver: u64, res_ver: u64) -> String {
    if result_hex {
        return format!("{:08X}", h.first);
    }
    // Line index was not ready during the search: compute the line number now if the document is unchanged
    let no = h.line_no.or_else(|| (doc_ver == res_ver).then(|| d.line_of(h.line_start)).flatten());
    no.map_or("?".into(), |n| (n + 1).to_string())
}

/// Chars kept before a match
const CTX_CHARS: usize = 80;
/// Binary mode: bytes shown before / after a match, and max bytes shown of the query
const HEX_BEFORE: u64 = 8;
const HEX_AFTER: u64 = 16;
const HEX_NEEDLE_MAX: usize = 32;

fn is_cont(b: u8) -> bool {
    b & 0xC0 == 0x80
}

/// Text snippet centered on the first match, with at most CTX_CHARS chars before it.
/// Cuts are aligned to UTF-8 char boundaries, never splitting a CJK char.
struct Snip {
    bytes: Vec<u8>,
    cut_front: bool,
    cut_back: bool,
}

fn text_snippet<D: TextDoc + ?Sized>(d: &D, h: &Hit, needle_len: usize) -> Snip {
    let (ls, le) = (h.line_start, h.line_end);
    let first = h.first.clamp(ls, le);
    // Before: read back at most CTX_CHARS chars (UTF-8 chars are at most 4 bytes)
    let pre_start = ls.max(first.saturating_sub(CTX_CHARS as u64 * 4));
    let pre = d.read(pre_start, first);
    let (mut i, mut chars) = (pre.len(), 0);
    while i > 0 && chars < CTX_CHARS {
        i -= 1;
        while i > 0 && is_cont(pre[i]) {
            i -= 1;
        }
        chars += 1;
    }
    // Read start landed inside a char: skip leading continuation bytes
    if pre_start + (i as u64) > ls {
        while i < pre.len() && is_cont(pre[i]) {
            i += 1;
        }
    }
    let cut_front = pre_start + (i as u64) > ls;
    // After: read up to SNIPPET bytes past the match (may be truncated again when the view is narrow)
    let post_end = le.min(first + SNIPPET.max(needle_len as u64 + 100));
    let mut post = d.read(first, post_end);
    let cut_back = post_end < le;
    if cut_back {
        // drop an incomplete trailing UTF-8 char
        if let Some(k) = post.iter().rposition(|&b| !is_cont(b)) {
            let need = match post[k] {
                0xC0..=0xDF => 2,
                0xE0..=0xEF => 3,
                0xF0..=0xF7 => 4,
                _ => 1,
            };
            if k + need > post.len() {
                post.truncate(k);
            }
        }
    } else if post.last() == Some(&b'\r') {
        post.pop();
    }
    let mut bytes = pre[i..].to_vec();
    bytes.extend_from_slice(&post);
    Snip { bytes, cut_front, cut_back }
}

/// Text of a result row: label + match count + content (matches highlighted)
fn row_job<D: TextDoc + ?Sized>(d: &D, h: &Hit, needle: &Pattern, label: &str, result_hex: bool, font: &FontId, v: &egui::Visuals) -> LayoutJob {
    let normal = TextFormat { font_id: font.clone(), color: v.text_color(), ..Default::default() };
    let weak = TextFormat { font_id: font.clone(), color: v.weak_text_color(), ..Default::default() };
    let hl = TextFormat {
        font_id: font.clone(),
        color: v.strong_text_color(),
        background: v.selection.bg_fill,
        ..Default::default()
    };
    let mut job = LayoutJob::default();
    job.append(label, 0.0, weak.clone());
    // Show the count when the line has several matches
    let count = match h.count {
        1 => String::new(),
        c if c >= search::MAX_COUNT_PER_LINE => format!("×{c}+"),
        c => format!("×{c}"),
    };
    job.append(&format!("{count:<7}"), 0.0, weak.clone());

    if result_hex {
        hex_row(&mut job, d, h, needle, &normal, &weak, &hl);
        return job;
    }
    let s = text_snippet(d, h, needle.len());
    if s.cut_front {
        job.append("…", 0.0, weak.clone());
    }
    let mut pos = 0;
    if !needle.is_empty() {
        for m in needle.find_iter(&s.bytes) {
            job.append(&clean(&s.bytes[pos..m]), 0.0, normal.clone());
            job.append(&clean(&s.bytes[m..m + needle.len()]), 0.0, hl.clone());
            pos = m + needle.len();
        }
    }
    job.append(&clean(&s.bytes[pos..]), 0.0, normal);
    if s.cut_back {
        job.append("…", 0.0, weak);
    }
    job
}

/// Binary-mode row: hex around the match + matching ASCII
fn hex_row<D: TextDoc + ?Sized>(job: &mut LayoutJob, d: &D, h: &Hit, needle: &Pattern, normal: &TextFormat, weak: &TextFormat, hl: &TextFormat) {
    let n = needle.len() as u64;
    let shown = n.min(HEX_NEEDLE_MAX as u64);
    let a = h.first.saturating_sub(HEX_BEFORE);
    let before = d.read(a, h.first);
    let mid = d.read(h.first, h.first + shown);
    let after = if shown < n { Vec::new() } else { d.read(h.first + n, h.first + n + HEX_AFTER) };
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02X} ")).collect::<String>();
    let ascii = |b: &[u8]| b.iter().map(|&x| if (0x20..0x7F).contains(&x) { x as char } else { '.' }).collect::<String>();
    if a > 0 {
        job.append("… ", 0.0, weak.clone());
    }
    job.append(&hex(&before), 0.0, normal.clone());
    job.append(hex(&mid).trim_end(), 0.0, hl.clone());
    job.append(" ", 0.0, normal.clone());
    if shown < n {
        job.append("… ", 0.0, weak.clone());
    }
    job.append(&hex(&after), 0.0, normal.clone());
    job.append(" │ ", 0.0, weak.clone());
    job.append(&ascii(&before), 0.0, normal.clone());
    job.append(&ascii(&mid), 0.0, hl.clone());
    job.append(&ascii(&after), 0.0, normal.clone());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::doc::Doc;
    use crate::core::search::{search, Ctl};

    fn doc_with(name: &str, data: &[u8]) -> Doc {
        let dir = std::env::temp_dir().join(format!("bigedit_findall_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, data).unwrap();
        let mut d = Doc::open(&p).unwrap();
        d.buf.wait_index();
        d
    }

    fn first_hit(d: &Doc, needle: &[u8]) -> Hit {
        search(&d.buf.snapshot(), &Pattern::exact(needle), 0, Dir::After, 10, &Ctl::default()).hits.remove(0)
    }

    fn finish(f: &mut FindAll) {
        let t = std::time::Instant::now();
        while f.job.is_some() {
            f.poll();
            assert!(t.elapsed().as_secs() < 30, "background search timed out");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn stale_detection_rerun_and_mixed_batches() {
        let mut d = doc_with("stale.txt", b"a KEY\nb\nc KEY\nd\n");
        let mut f = FindAll { query: "KEY".into(), start: "1".into(), ..Default::default() };
        f.begin(&d, Kind::New(Dir::After), false);
        finish(&mut f);
        assert_eq!(f.results.len(), 2);
        assert!(!f.is_stale(&d));

        // Document edited after the search: stale
        d.buf.insert(0, b"new KEY line\n");
        assert!(f.is_stale(&d));
        // Search again: start "line 1" is recomputed from current content, so the new line is found too
        f.query = "changed".into(); // later edits to the query field do not affect search again
        f.rerun(&d);
        finish(&mut f);
        assert!(!f.is_stale(&d));
        assert_eq!(f.results.iter().map(|h| h.line_start).collect::<Vec<_>>(), vec![0, 13, 21]);

        // Batches with an edit in between: still marked stale even when the version matches
        let mut f = FindAll { query: "KEY".into(), start: "1".into(), lines: 1, ..Default::default() };
        f.begin(&d, Kind::New(Dir::After), false);
        finish(&mut f);
        assert!(f.next_after.is_some());
        d.buf.insert(0, b"x");
        f.begin(&d, Kind::MoreAfter, false);
        finish(&mut f);
        assert_eq!(f.version, d.version());
        assert!(f.is_stale(&d), "mixed-version results must be stale");
        f.rerun(&d);
        finish(&mut f);
        assert!(!f.is_stale(&d));
    }

    #[test]
    fn long_line_snippet_is_centered_on_match() {
        let mut data = vec![b'a'; 100_000];
        data.extend_from_slice(b"NEEDLE");
        data.extend(vec![b'b'; 100_000]);
        let d = doc_with("long.txt", &data);
        let s = text_snippet(&d, &first_hit(&d, b"NEEDLE"), 6);
        assert!(s.cut_front && s.cut_back);
        assert!(s.bytes.starts_with(&[b'a'; CTX_CHARS]));
        assert_eq!(&s.bytes[CTX_CHARS..CTX_CHARS + 6], b"NEEDLE");
        assert!(s.bytes.len() <= CTX_CHARS + SNIPPET as usize);
    }

    #[test]
    fn cjk_snippet_never_splits_characters() {
        for pad in 0..3 {
            // pad ASCII chars so the read start lands on different bytes of a CJK char
            let mut data = "x".repeat(pad).into_bytes();
            data.extend("中".repeat(1000).bytes());
            data.extend_from_slice(b"KEY");
            data.extend("文".repeat(1000).bytes());
            let d = doc_with("cjk.txt", &data);
            let s = text_snippet(&d, &first_hit(&d, b"KEY"), 3);
            let text = std::str::from_utf8(&s.bytes).expect("snippet must be valid UTF-8");
            assert!(s.cut_front && s.cut_back);
            assert!(text.starts_with(&"中".repeat(CTX_CHARS)), "pad {pad}");
            assert!(text.contains("KEY文"));
        }
    }

    #[test]
    fn short_lines_and_crlf_are_not_cut() {
        let d = doc_with("short.txt", b"ab KEY cd\r\nnext KEY\n");
        let s = text_snippet(&d, &first_hit(&d, b"KEY"), 3);
        assert_eq!(s.bytes, b"ab KEY cd");
        assert!(!s.cut_front && !s.cut_back);
        // Match near the start of a long line: nothing cut before it
        let mut data = b"0123456789 KEY ".to_vec();
        data.extend(vec![b'z'; 10_000]);
        let d = doc_with("near.txt", &data);
        let s = text_snippet(&d, &first_hit(&d, b"KEY"), 3);
        assert!(!s.cut_front && s.cut_back);
        assert!(s.bytes.starts_with(b"0123456789 KEY"));
    }

    #[test]
    fn hex_row_shows_bytes_around_match() {
        let mut data: Vec<u8> = (0u8..=255).collect();
        data.extend_from_slice(b"\xFF\xD8\xFF");
        let d = doc_with("bin.bin", &data);
        let h = first_hit(&d, b"\x10\x11\x12");
        let v = egui::Visuals::dark();
        let job = row_job(&d, &h, &Pattern::exact(b"\x10\x11\x12"), "00000010  ", true, &FontId::monospace(13.0), &v);
        assert!(job.text.contains("08 09 0A 0B 0C 0D 0E 0F 10 11 12 13 14"), "{}", job.text);
        assert!(job.text.contains("… "), "shows … when more bytes precede");
        // The query part is highlighted
        let hl: Vec<&str> = job
            .sections
            .iter()
            .filter(|s| s.format.background == v.selection.bg_fill)
            .map(|s| &job.text[s.byte_range.start.0..s.byte_range.end.0])
            .collect();
        assert_eq!(hl, vec!["10 11 12", "..."]);
    }
}

/// Bytes to displayable text: Tab becomes a space, control chars become ·
fn clean(b: &[u8]) -> String {
    String::from_utf8_lossy(b)
        .chars()
        .map(|c| match c {
            '\t' => ' ',
            c if c.is_control() => '·',
            c => c,
        })
        .collect()
}
