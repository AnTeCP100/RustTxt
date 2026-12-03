//! 「搜尋全部」面板：視窗底部可調整高度的面板。
//! 背景搜尋（search::Job）、結果邊找邊出現、點一下跳到該處、接續找下一批 / 上一批。

use crate::doc::{parse_hex, to_hex, Doc};
use crate::gui::close_button;
use crate::pattern::Pattern;
use crate::search::{self, Batch, Dir, Hit, Job};
use eframe::egui::{self, text::LayoutJob, text::TextWrapping, FontId, Key, TextFormat};
use std::borrow::Cow;

/// 結果列表中，符合處之後最多讀取的位元組數
const SNIPPET: u64 = 400;

/// 進行中的搜尋是哪一種：新的搜尋，或接續（往後 / 往前）
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    New(Dir),
    MoreAfter,
    MoreBefore,
}

/// 上一次「新的搜尋」的條件，給「重新搜尋」使用
#[derive(Clone)]
struct LastQuery {
    needle: Pattern,
    /// 輸入框的文字與是否為十六進位（給編輯區標亮 / F3 用）
    text: String,
    hex: bool,
    match_case: bool,
    /// 起點輸入框的文字（行號或位移）；空字串表示當時用游標位置
    start_text: String,
    /// 當時實際使用的起點位移
    start: u64,
    dir: Dir,
    lines: usize,
    hex_mode: bool,
}

/// 面板要求 App 做的事
pub enum Action {
    /// 選取 [at, at+len) 並捲動到該處
    Jump { at: u64, len: u64 },
    /// 開始了新的搜尋：把它設為目前的搜尋字串（編輯區標亮、F3 接續）
    SetSearch { text: String, hex: bool, match_case: bool },
}

pub struct FindAll {
    pub open: bool,
    query: String,
    hex: bool,
    /// 大小寫需一致（預設不分大小寫；十六進位一律完全相同）
    match_case: bool,
    /// 起點：一般模式為行號（1 起算），二進位模式為位移；留空 = 游標位置
    start: String,
    dir: Dir,
    lines: usize,
    job: Option<(Job, Kind)>,
    /// (找到的行數, 部分結果)；行數沒變就不重新複製
    partial: (usize, Vec<Hit>),
    results: Vec<Hit>,
    /// 目前結果所用的關鍵字（之後修改輸入框不影響「繼續」）
    needle: Pattern,
    next_after: Option<u64>,
    next_before: Option<u64>,
    version: u64,
    /// 目前結果是在二進位模式下搜尋的（列表顯示位移而非行號）
    result_hex: bool,
    status: String,
    selected: Option<usize>,
    focus_query: bool,
    last: Option<LastQuery>,
    /// 結果由不同版本的文件拼成（搜尋後修改了文件，再按「繼續找」）
    mixed: bool,
    /// 本畫面開始了新的搜尋，要通知 App 設為目前的搜尋字串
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
    /// 開啟面板：關鍵字預設為選取內容（或上次搜尋），起點預設為游標所在行
    pub fn open_with(&mut self, d: &Doc, hex_mode: bool) {
        self.open = true;
        self.focus_query = true;
        self.hex = d.search_hex;
        self.match_case = d.match_case;
        let sel = if self.hex {
            d.selected_bytes(300).and_then(Result::ok).map(|b| to_hex(&b))
        } else {
            d.selected_text().and_then(Result::ok).filter(|s| !s.contains('\n') && s.len() < 1000)
        };
        if let Some(s) = sel {
            self.query = s;
        } else if self.query.is_empty() {
            self.query = d.last_search.clone();
        }
        self.start = cursor_start(d, hex_mode);
    }

    /// 停止進行中的搜尋（釋放快照與 mmap）；有停止時回傳 true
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

    /// 開新文件時清除結果
    pub fn reset(&mut self) {
        self.stop();
        self.results.clear();
        self.next_after = None;
        self.next_before = None;
        self.selected = None;
        self.status.clear();
        self.last = None;
        self.mixed = false;
    }

    fn begin(&mut self, d: &Doc, kind: Kind, hex_mode: bool) {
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
                        self.status = "請輸入搜尋字串".into();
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

    fn spawn(&mut self, d: &Doc, kind: Kind, start: u64, dir: Dir, lines: usize) {
        if let Kind::New(_) = kind {
            self.results.clear();
            self.next_after = None;
            self.next_before = None;
            self.selected = None;
            self.mixed = false;
        }
        self.partial = (0, Vec::new());
        self.status.clear();
        self.job = Some((Job::spawn(d.buf.snapshot(), self.needle.clone(), start, dir, lines), kind));
    }

    /// 結果是否可能已過期：搜尋後文件被修改過
    fn is_stale(&self, d: &Doc) -> bool {
        self.job.is_none() && !self.results.is_empty() && (self.mixed || d.buf.version() != self.version)
    }

    /// 用上一次搜尋的條件重新搜尋。起點若是輸入的行號，依目前內容重新換算位置
    fn rerun(&mut self, d: &Doc) {
        if self.job.is_some() {
            return;
        }
        let Some(q) = self.last.clone() else { return };
        let start = if q.start_text.is_empty() {
            q.start.min(d.buf.len())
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

    /// 背景工作完成時合併結果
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
        // 文件在兩批之間被修改過：結果混雜了不同版本
        if !matches!(kind, Kind::New(_)) && b.version != self.version {
            self.mixed = true;
        }
        match kind {
            Kind::New(dir) => {
                self.results = b.hits;
                self.next_after = b.next_after;
                self.next_before = b.next_before;
                if cancelled {
                    // 取消時不知道後面還有沒有：允許從已找到的位置接續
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
                // 前面插入了 n 行：選取的索引跟著位移
                self.selected = self.selected.map(|s| s + n);
            }
        }
        self.version = b.version;
        let mut s = format!("找到 {} 行", self.results.len());
        if cancelled {
            s.push_str("（已取消）");
        }
        match (self.next_before.is_some(), self.next_after.is_some()) {
            (false, false) => s.push_str("，已全部列出"),
            (true, false) => s.push_str("，前面還有"),
            (false, true) => s.push_str("，後面還有"),
            (true, true) => s.push_str("，前後都還有"),
        }
        self.status = s;
    }

    /// 要顯示的列：執行中時把部分結果合併到既有結果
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

    pub fn show(&mut self, ui: &mut egui::Ui, d: &Doc, hex_mode: bool) -> Option<Action> {
        self.poll();
        let mut action = None;
        let running = self.job.is_some();

        // ---- 第一列：搜尋條件 ----
        ui.horizontal(|ui| {
            ui.label("搜尋全部:");
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .desired_width(220.0)
                    .hint_text(if self.hex { "例如 FF D8 FF" } else { "關鍵字" }),
            );
            if std::mem::take(&mut self.focus_query) {
                r.request_focus();
            }
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            ui.checkbox(&mut self.hex, "十六進位").on_hover_text("以位元組搜尋");
            ui.add_enabled(!self.hex, egui::Checkbox::new(&mut self.match_case, "大小寫需一致"))
                .on_hover_text("不勾選時英文字母不分大小寫")
                .on_disabled_hover_text("十六進位搜尋一律完全相同");
            ui.separator();
            ui.label("起點:");
            ui.add(
                egui::TextEdit::singleline(&mut self.start)
                    .desired_width(90.0)
                    .hint_text(if hex_mode { "游標位移" } else { "游標所在行" }),
            )
            .on_hover_text(if hex_mode {
                "位移：十進位或 0x 開頭的十六進位；留空 = 游標位置"
            } else {
                "行號（1 起算）；留空 = 游標所在行"
            });
            if ui
                .button("目前位置")
                .on_hover_text(if hex_mode { "把起點設為游標所在位移" } else { "把起點設為游標所在行" })
                .clicked()
            {
                self.start = cursor_start(d, hex_mode);
            }
            ui.radio_value(&mut self.dir, Dir::After, "之後");
            ui.radio_value(&mut self.dir, Dir::Before, "之前");
            ui.radio_value(&mut self.dir, Dir::Around, "前後各半");
            ui.separator();
            ui.label("行數:");
            ui.add(egui::DragValue::new(&mut self.lines).range(search::MIN_LINES..=search::MAX_LINES).speed(5));
            ui.separator();
            if running {
                if ui.button("取消").clicked() {
                    if let Some((j, _)) = &self.job {
                        j.cancel();
                    }
                }
            } else if ui.button("搜尋").clicked() || enter {
                self.begin(d, Kind::New(self.dir), hex_mode);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if close_button(ui).on_hover_text("關閉搜尋全部").clicked() {
                    self.open = false;
                    self.stop();
                }
            });
        });

        // ---- 第二列：接續按鈕、進度 / 狀態 ----
        ui.horizontal(|ui| {
            let can = !running;
            if ui
                .add_enabled(can && self.next_before.is_some(), egui::Button::new(format!("▲ 往前找 {} 行", self.lines)))
                .clicked()
            {
                self.begin(d, Kind::MoreBefore, hex_mode);
            }
            if ui
                .add_enabled(can && self.next_after.is_some(), egui::Button::new(format!("▼ 繼續找 {} 行", self.lines)))
                .clicked()
            {
                self.begin(d, Kind::MoreAfter, hex_mode);
            }
            ui.separator();
            if let Some((j, _)) = &self.job {
                ui.add(
                    egui::ProgressBar::new(j.progress())
                        .desired_width(240.0)
                        .text(format!("搜尋中… 已找到 {} 行", j.found_count())),
                );
            } else {
                ui.label(&self.status);
            }
        });
        // ---- 結果過期提示 ----
        if self.is_stale(d) {
            ui.horizontal(|ui| {
                ui.colored_label(ui.visuals().warn_fg_color, "注意：文件在搜尋後已修改，結果的位置可能不正確");
                if ui.button("重新搜尋").on_hover_text("用上次的搜尋條件重新搜尋").clicked() {
                    self.rerun(d);
                }
            });
        }
        ui.separator();

        // ---- 結果列表（只繪製看得到的列）----
        let font = FontId::monospace(13.0);
        let row_h = ui.fonts_mut(|f| f.row_height(&font)) + 4.0;
        let needle = self.needle.clone();
        let result_hex = self.result_hex;
        let doc_ver = d.buf.version();
        let selected = self.selected;
        let visuals = ui.visuals().clone();
        let rows = self.rows().into_owned();
        // 行號欄寬：結果由上到下排序，最後一列的行號 / 位移最大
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

/// 解析起點：一般模式為行號（1 起算），二進位模式為位移（十進位或 0x）；空字串 = 游標位置
fn parse_start(d: &Doc, text: &str, hex_mode: bool) -> Result<u64, String> {
    let s = text.trim();
    if s.is_empty() {
        return Ok(d.cursor);
    }
    if hex_mode {
        let v = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            Some(h) => u64::from_str_radix(h, 16),
            None => s.parse(),
        };
        return v.map(|o| o.min(d.buf.len())).map_err(|_| "起點位移格式錯誤（十進位或 0x 開頭的十六進位）".to_string());
    }
    let n: u64 = s.parse().map_err(|_| "起點行號格式錯誤".to_string())?;
    d.buf
        .offset_of_line(n.saturating_sub(1))
        .ok_or_else(|| "行索引建立中，請稍候，或把起點留空以使用游標位置".to_string())
}

/// 游標位置當作起點的文字：一般模式為行號（1 起算），二進位模式為 0x 位移。
/// 行索引尚未完成時回傳空字串（= 搜尋時使用游標位置）
fn cursor_start(d: &Doc, hex_mode: bool) -> String {
    if hex_mode {
        format!("0x{:X}", d.cursor)
    } else {
        d.buf.line_of(d.cursor).map_or(String::new(), |l| (l + 1).to_string())
    }
}

/// 列表左側的標示：一般模式為行號（1 起算），二進位模式為符合處的位移
fn label_of(d: &Doc, h: &Hit, result_hex: bool, doc_ver: u64, res_ver: u64) -> String {
    if result_hex {
        return format!("{:08X}", h.first);
    }
    // 搜尋時行索引尚未完成：文件沒改過的話，現在補算行號
    let no = h.line_no.or_else(|| (doc_ver == res_ver).then(|| d.buf.line_of(h.line_start)).flatten());
    no.map_or("?".into(), |n| (n + 1).to_string())
}

/// 符合處前面保留的字元數
const CTX_CHARS: usize = 80;
/// 二進位模式：符合處前 / 後顯示的位元組數，以及關鍵字最多顯示的位元組數
const HEX_BEFORE: u64 = 8;
const HEX_AFTER: u64 = 16;
const HEX_NEEDLE_MAX: usize = 32;

fn is_cont(b: u8) -> bool {
    b & 0xC0 == 0x80
}

/// 文字片段：以第一個符合處為中心，前面最多 CTX_CHARS 個字元。
/// 切斷處對齊 UTF-8 字元邊界，不會出現半個中文字。
struct Snip {
    bytes: Vec<u8>,
    cut_front: bool,
    cut_back: bool,
}

fn text_snippet(d: &Doc, h: &Hit, needle_len: usize) -> Snip {
    let (ls, le) = (h.line_start, h.line_end);
    let first = h.first.clamp(ls, le);
    // 前段：往前讀最多 CTX_CHARS 個字元（UTF-8 一個字元最多 4 位元組）
    let pre_start = ls.max(first.saturating_sub(CTX_CHARS as u64 * 4));
    let pre = d.buf.read(pre_start, first);
    let (mut i, mut chars) = (pre.len(), 0);
    while i > 0 && chars < CTX_CHARS {
        i -= 1;
        while i > 0 && is_cont(pre[i]) {
            i -= 1;
        }
        chars += 1;
    }
    // 讀取起點落在字元中間：跳過開頭的延續位元組
    if pre_start + (i as u64) > ls {
        while i < pre.len() && is_cont(pre[i]) {
            i += 1;
        }
    }
    let cut_front = pre_start + (i as u64) > ls;
    // 後段：符合處之後讀到 SNIPPET 位元組為止（畫面寬度不夠時會再被截斷顯示）
    let post_end = le.min(first + SNIPPET.max(needle_len as u64 + 100));
    let mut post = d.buf.read(first, post_end);
    let cut_back = post_end < le;
    if cut_back {
        // 尾端不完整的 UTF-8 字元去掉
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

/// 一列結果的文字：標示 + 符合數 + 內容（符合處加底色）
fn row_job(d: &Doc, h: &Hit, needle: &Pattern, label: &str, result_hex: bool, font: &FontId, v: &egui::Visuals) -> LayoutJob {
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
    // 這一行有多處符合時標示數量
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

/// 二進位模式的一列：符合處前後的十六進位 + 對應的 ASCII
fn hex_row(job: &mut LayoutJob, d: &Doc, h: &Hit, needle: &Pattern, normal: &TextFormat, weak: &TextFormat, hl: &TextFormat) {
    let n = needle.len() as u64;
    let shown = n.min(HEX_NEEDLE_MAX as u64);
    let a = h.first.saturating_sub(HEX_BEFORE);
    let before = d.buf.read(a, h.first);
    let mid = d.buf.read(h.first, h.first + shown);
    let after = if shown < n { Vec::new() } else { d.buf.read(h.first + n, h.first + n + HEX_AFTER) };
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
    use crate::search::{search, Ctl};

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
            assert!(t.elapsed().as_secs() < 30, "背景搜尋逾時");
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

        // 搜尋後修改文件：過期
        d.buf.insert(0, b"new KEY line\n");
        assert!(f.is_stale(&d));
        // 重新搜尋：起點「第 1 行」依目前內容重新換算，新加的那行也找得到
        f.query = "changed".into(); // 輸入框之後被改過也不影響重新搜尋
        f.rerun(&d);
        finish(&mut f);
        assert!(!f.is_stale(&d));
        assert_eq!(f.results.iter().map(|h| h.line_start).collect::<Vec<_>>(), vec![0, 13, 21]);

        // 分批找，兩批之間修改文件：即使版本號已一致，結果仍標示為過期
        let mut f = FindAll { query: "KEY".into(), start: "1".into(), lines: 1, ..Default::default() };
        f.begin(&d, Kind::New(Dir::After), false);
        finish(&mut f);
        assert!(f.next_after.is_some());
        d.buf.insert(0, b"x");
        f.begin(&d, Kind::MoreAfter, false);
        finish(&mut f);
        assert_eq!(f.version, d.buf.version());
        assert!(f.is_stale(&d), "混雜不同版本的結果要標示過期");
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
            // 用 pad 個 ASCII 讓讀取起點落在中文字的不同位元組上
            let mut data = "x".repeat(pad).into_bytes();
            data.extend("中".repeat(1000).bytes());
            data.extend_from_slice(b"KEY");
            data.extend("文".repeat(1000).bytes());
            let d = doc_with("cjk.txt", &data);
            let s = text_snippet(&d, &first_hit(&d, b"KEY"), 3);
            let text = std::str::from_utf8(&s.bytes).expect("片段必須是完整的 UTF-8");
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
        // 符合處靠近長行的開頭：前面不截斷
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
        assert!(job.text.contains("… "), "前面有更多位元組時顯示 …");
        // 關鍵字部分有底色
        let hl: Vec<&str> = job
            .sections
            .iter()
            .filter(|s| s.format.background == v.selection.bg_fill)
            .map(|s| &job.text[s.byte_range.start.0..s.byte_range.end.0])
            .collect();
        assert_eq!(hl, vec!["10 11 12", "..."]);
    }
}

/// 位元組轉成可顯示的文字：Tab 換成空白，控制字元換成 ·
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
