//! 圖形介面 (egui)：自行繪製可見範圍內的行，不把整份檔案交給 GUI 元件。

use crate::doc::{char_width, decode, human, to_hex, Doc, MAX_LINE_READ};
use crate::hex::{self, HexView};
use crate::findall::{self, FindAll};
use crate::pattern::Pattern;
use crate::save::SaveJob;
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, Event, EventFilter, FontData, FontDefinitions, FontFamily, FontId,
    IMEPurpose, ImeEvent, Key, Modifiers, Pos2, Rect, Sense, Stroke, ViewportCommand,
};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

const SCROLLBAR_W: f32 = 14.0;
const PAD_X: f32 = 6.0;

#[derive(Clone, Copy, PartialEq)]
enum PromptKind {
    Find,
    Goto,
}

/// 等待使用者確認「放棄未儲存的修改」的動作
enum Pending {
    Open(PathBuf),
    Quit,
}

pub struct App {
    doc: Option<Doc>,
    /// 視窗第一行的起始位移
    top: u64,
    /// 水平捲動（欄）
    col_off: usize,
    rows: usize,
    cols: usize,
    font_size: f32,
    msg: String,
    prompt: Option<PromptKind>,
    prompt_text: String,
    /// 搜尋方向：true = 向上
    search_up: bool,
    focus_prompt: bool,
    focus_editor: bool,
    /// 輸入法組字中的文字
    preedit: String,
    /// 本畫面需要捲動到游標處（0 = 否，1 = 剛好可見，2 = 置中）
    follow: u8,
    wheel_acc: f32,
    pending: Option<Pending>,
    allow_close: bool,
    title: String,
    /// 二進位（十六進位）模式
    hex_mode: bool,
    hex: HexView,
    about_open: bool,
    icon_tex: Option<egui::TextureHandle>,
    /// 「搜尋全部」面板（含進行中的背景搜尋）
    find_all: FindAll,
    /// 在編輯區標亮搜尋字串
    highlight: bool,
    /// 進行中的背景存檔
    saving: Option<SaveJob>,
    /// 存檔成功後要執行的動作（存檔中要求開檔 / 關閉，或確認對話框選了「儲存」）
    after_save: Option<Pending>,
    /// 開始存檔時停止了搜尋全部
    save_stopped_search: bool,
    /// 存檔時把原檔保留為「檔名.bak」。預設關閉，不記錄（每次啟動都是關閉）
    keep_bak: bool,
    /// 進行中的存檔開始時的 keep_bak
    save_keep_bak: bool,
}

pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION_MAJOR"), ".", env!("CARGO_PKG_VERSION_MINOR"));
const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

fn load_cjk_font(ctx: &egui::Context) {
    let candidates = [
        "C:/Windows/Fonts/msjh.ttc",
        "C:/Windows/Fonts/msjh.ttf",
        "C:/Windows/Fonts/msyh.ttc",
        "C:/Windows/Fonts/mingliu.ttc",
        "C:/Windows/Fonts/simsun.ttc",
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/STHeiti Medium.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
    ];
    let Some(bytes) = candidates.iter().find_map(|p| std::fs::read(p).ok()) else { return };
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert("cjk".into(), Arc::new(FontData::from_owned(bytes)));
    for fam in [FontFamily::Proportional, FontFamily::Monospace] {
        fonts.families.entry(fam).or_default().push("cjk".into());
    }
    ctx.set_fonts(fonts);
}

fn normalize_newlines(s: &str, nl: &[u8]) -> Vec<u8> {
    let s = s.replace("\r\n", "\n");
    if nl == b"\r\n" { s.replace('\n', "\r\n").into_bytes() } else { s.into_bytes() }
}

impl App {
    fn new(path: Option<PathBuf>) -> Self {
        let mut app = App {
            doc: None,
            top: 0,
            col_off: 0,
            rows: 30,
            cols: 80,
            font_size: 15.0,
            msg: "拖放檔案到視窗，或按 Ctrl+O 開啟".into(),
            prompt: None,
            prompt_text: String::new(),
            search_up: false,
            focus_prompt: false,
            focus_editor: true,
            preedit: String::new(),
            follow: 0,
            wheel_acc: 0.0,
            pending: None,
            allow_close: false,
            title: String::new(),
            hex_mode: false,
            hex: HexView::default(),
            about_open: false,
            icon_tex: None,
            find_all: FindAll::default(),
            highlight: true,
            saving: None,
            after_save: None,
            save_stopped_search: false,
            keep_bak: false,
            save_keep_bak: false,
        };
        if let Some(p) = path {
            app.open_path(p);
        }
        app
    }

    // ---------- 檔案 ----------

    fn is_dirty(&self) -> bool {
        self.doc.as_ref().is_some_and(|d| d.buf.is_dirty())
    }

    /// 停止進行中的搜尋全部（釋放它持有的文件快照與 mmap）；有停止時回傳 true
    fn stop_find_job(&mut self) -> bool {
        self.find_all.stop()
    }

    fn open_find_all(&mut self) {
        if let Some(d) = &self.doc {
            self.find_all.open_with(d, self.hex_mode);
        }
    }

    fn open_path(&mut self, p: PathBuf) {
        self.find_all.reset();
        let t = Instant::now();
        match Doc::open(&p) {
            Ok(mut d) => {
                let binary = d.looks_binary();
                // 「大小寫需一致」沿用上一份文件的設定
                d.match_case = self.doc.as_ref().is_some_and(|o| o.match_case);
                self.doc = Some(d);
                self.top = 0;
                self.col_off = 0;
                self.preedit.clear();
                self.focus_editor = true;
                self.msg = format!("開檔 {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
                self.hex_mode = !binary;
                self.toggle_hex();
                if binary {
                    self.msg.push_str("  偵測到二進位檔，已切換為二進位模式（Ctrl+B 切換）");
                }
            }
            Err(e) => self.msg = format!("無法開啟 {}: {e}", p.display()),
        }
    }

    /// 切換文字 / 二進位模式
    fn toggle_hex(&mut self) {
        self.hex_mode = !self.hex_mode;
        self.preedit.clear();
        self.focus_editor = true;
        self.follow = 2;
        if let Some(d) = self.doc.as_mut() {
            d.raw = self.hex_mode;
            d.search_hex = self.hex_mode;
            d.break_undo_group();
            if self.hex_mode {
                self.hex.reset(d);
            }
        }
    }

    fn request_open(&mut self, p: PathBuf) {
        if self.saving.is_some() {
            self.msg = format!("儲存完成後開啟「{}」", p.display());
            self.after_save = Some(Pending::Open(p));
        } else if self.is_dirty() {
            self.pending = Some(Pending::Open(p));
        } else {
            self.open_path(p);
        }
    }

    fn open_dialog(&mut self) {
        if let Some(p) = rfd::FileDialog::new().pick_file() {
            self.request_open(p);
        }
    }

    fn save(&mut self, save_as: bool) {
        if self.saving.is_some() {
            self.msg = "正在儲存中，請稍候".into();
            return;
        }
        let Some(d) = self.doc.as_ref() else { return };
        let target = if save_as {
            let mut dlg = rfd::FileDialog::new().set_file_name(&d.name);
            if let Some(dir) = d.path.parent() {
                dlg = dlg.set_directory(dir);
            }
            match dlg.save_file() {
                Some(p) => Some(p),
                None => return,
            }
        } else {
            None
        };
        let dest = target.clone().unwrap_or_else(|| d.path.clone());
        // 唯讀檔：詢問是否解除唯讀後儲存
        if crate::fsutil::is_readonly(&dest) {
            let name = dest.file_name().map_or_else(|| dest.display().to_string(), |n| n.to_string_lossy().into_owned());
            let go = rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Warning)
                .set_title("BigEdit")
                .set_description(format!("「{name}」是唯讀檔案。\n\n要解除唯讀並儲存嗎？"))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            if go != rfd::MessageDialogResult::Yes {
                self.msg = "已取消儲存（檔案是唯讀）".into();
                return;
            }
            if let Err(e) = crate::fsutil::clear_readonly(&dest) {
                self.msg = format!("無法解除唯讀：{e}");
                return;
            }
        }
        // 空間不足時先擋下，免得寫了很久才失敗
        if let Err(s) = crate::fsutil::check_space(&dest, &crate::buffer::tmp_path(&dest), d.buf.len()) {
            let where_ = dest.parent().map_or_else(String::new, |p| format!("「{}」", p.display()));
            let base = format!("磁碟空間不足：{where_}需要 {}，目前可用 {}。", human(s.need), human(s.avail));
            if s.compressed {
                // NTFS 壓縮時實際佔用較少，讓使用者決定是否嘗試（失敗也不會損壞原檔）
                let go = rfd::MessageDialog::new()
                    .set_level(rfd::MessageLevel::Warning)
                    .set_title("BigEdit")
                    .set_description(format!("{base}\n\n此位置啟用了 NTFS 壓縮，實際需要的空間可能較少。\n仍要嘗試儲存嗎？（失敗時原檔不會受影響）"))
                    .set_buttons(rfd::MessageButtons::YesNo)
                    .show();
                if go != rfd::MessageDialogResult::Yes {
                    self.msg = "已取消儲存".into();
                    return;
                }
            } else {
                rfd::MessageDialog::new()
                    .set_level(rfd::MessageLevel::Error)
                    .set_title("BigEdit")
                    .set_description(format!("{base}\n\n請釋放空間，或用「另存新檔」存到其他磁碟。檔案尚未儲存。"))
                    .show();
                self.msg = format!("儲存失敗：{base}");
                return;
            }
        }
        // 背景搜尋持有原檔的 mmap，Windows 無法取代被映射的檔案：先停止搜尋
        self.save_stopped_search = self.stop_find_job();
        let Some(d) = self.doc.as_mut() else { return };
        self.saving = Some(d.start_save(target.as_deref()));
        self.save_keep_bak = self.keep_bak;
        self.msg = "儲存中，期間無法編輯…".into();
    }

    fn open_prompt(&mut self, kind: PromptKind) {
        if kind == PromptKind::Find {
            if let Some(d) = &self.doc {
                // 有選取時用它當搜尋字串（十六進位搜尋時轉成 "4A 6F" 形式）
                let sel = if d.search_hex {
                    d.selected_bytes(300).and_then(Result::ok).map(|b| to_hex(&b))
                } else {
                    d.selected_text().and_then(Result::ok).filter(|s| !s.contains('\n') && s.len() < 1000)
                };
                self.prompt_text = sel.unwrap_or_else(|| d.last_search.clone());
            }
        } else {
            self.prompt_text.clear();
        }
        self.prompt = Some(kind);
        self.focus_prompt = true;
    }

    fn run_prompt(&mut self) {
        let (Some(kind), Some(d)) = (self.prompt, self.doc.as_mut()) else { return };
        match kind {
            PromptKind::Find => {
                let fresh = d.last_search != self.prompt_text;
                d.last_search = self.prompt_text.clone();
                let r = if self.search_up { d.find_prev() } else { d.find_next(fresh) };
                self.msg = r.map_or_else(|e| e, |m| format!("{m}  F3 下一個 / Shift+F3 上一個"));
                self.follow = 2;
                self.focus_prompt = true;
            }
            PromptKind::Goto => {
                let r = if self.hex_mode { d.goto_offset(&self.prompt_text) } else { d.goto(&self.prompt_text) };
                match r {
                    Ok(()) => {
                        self.follow = 2;
                        self.prompt = None;
                        self.focus_editor = true;
                    }
                    Err(m) => {
                        self.msg = m;
                        self.focus_prompt = true;
                    }
                }
            }
        }
    }

    /// F3 / Shift+F3 / 選單：依指定方向找下一個符合處
    fn find_dir(&mut self, up: bool) {
        self.search_up = up;
        let Some(d) = self.doc.as_mut() else { return };
        // 搜尋列開著且內容已修改時，以搜尋列的文字為準
        if self.prompt == Some(PromptKind::Find) && !self.prompt_text.is_empty() {
            d.last_search = self.prompt_text.clone();
        }
        let r = if up { d.find_prev() } else { d.find_next(false) };
        self.msg = r.unwrap_or_else(|e| e);
        self.follow = 2;
    }

    fn undo(&mut self, redo: bool) {
        let Some(d) = self.doc.as_mut() else { return };
        let ok = if redo { d.redo() } else { d.undo() };
        if !ok {
            self.msg = if redo { "沒有可重做的動作" } else { "沒有可復原的動作" }.into();
        }
        self.follow = 1;
    }

    fn copy(&mut self, ctx: &egui::Context, cut: bool) {
        let Some(d) = self.doc.as_mut() else { return };
        let text = if self.hex_mode { hex::copy_text(d, self.hex.ascii) } else { d.selected_text() };
        match text {
            Some(Ok(s)) => {
                ctx.copy_text(s);
                if cut {
                    d.delete_selection();
                    self.follow = 1;
                }
            }
            Some(Err(m)) => self.msg = m,
            None => {}
        }
    }

    // ---------- 全域快捷鍵 ----------

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let cmd = Modifiers::COMMAND;
        let take = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        let save_as = take(cmd | Modifiers::SHIFT, Key::S);
        let save = take(cmd, Key::S);
        let open = take(cmd, Key::O);
        // Ctrl+Shift+F 要先取，否則會被 Ctrl+F 吃掉
        let find_all = take(cmd | Modifiers::SHIFT, Key::F);
        let find = take(cmd, Key::F);
        let goto = take(cmd, Key::G);
        let binary = take(cmd, Key::B);
        // Shift+F3 要先取，否則會被不帶修飾鍵的 F3 吃掉
        let shift_f3 = take(Modifiers::SHIFT, Key::F3);
        let f3 = take(Modifiers::NONE, Key::F3);
        let esc = self.prompt.is_some() && take(Modifiers::NONE, Key::Escape);
        let zoom_in = take(cmd, Key::Plus) | take(cmd, Key::Equals);
        let zoom_out = take(cmd, Key::Minus);
        if save_as {
            self.save(true);
        } else if save {
            self.save(false);
        }
        if open {
            self.open_dialog();
        }
        if find_all {
            self.open_find_all();
        } else if find {
            self.open_prompt(PromptKind::Find);
        }
        if goto {
            self.open_prompt(PromptKind::Goto);
        }
        if binary {
            self.toggle_hex();
        }
        if shift_f3 {
            self.find_dir(true);
        } else if f3 {
            self.find_dir(false);
        }
        if esc {
            self.prompt = None;
            self.focus_editor = true;
        }
        if zoom_in {
            self.font_size = (self.font_size + 1.0).min(48.0);
        }
        if zoom_out {
            self.font_size = (self.font_size - 1.0).max(8.0);
        }
    }

    // ---------- 介面 ----------

    fn menu(&mut self, ui: &mut egui::Ui) {
        let has_doc = self.doc.is_some();
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("檔案", |ui| {
                if ui.button("開啟…        Ctrl+O").clicked() {
                    self.open_dialog();
                }
                if ui.add_enabled(has_doc, egui::Button::new("儲存          Ctrl+S")).clicked() {
                    self.save(false);
                }
                if ui.add_enabled(has_doc, egui::Button::new("另存新檔…  Ctrl+Shift+S")).clicked() {
                    self.save(true);
                }
                ui.checkbox(&mut self.keep_bak, "存檔時保留 .bak").on_hover_text(
                    "儲存時把原本的檔案保留為「檔名.bak」（覆寫舊的 .bak）。\n只在本次執行有效，下次開啟時預設關閉。",
                );
                ui.separator();
                if ui.button("結束").clicked() {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                }
            });
            ui.menu_button("編輯", |ui| {
                if ui.add_enabled(has_doc, egui::Button::new("復原      Ctrl+Z")).clicked() {
                    self.undo(false);
                }
                if ui.add_enabled(has_doc, egui::Button::new("重做      Ctrl+Y")).clicked() {
                    self.undo(true);
                }
                ui.separator();
                if ui.add_enabled(has_doc, egui::Button::new("剪下      Ctrl+X")).clicked() {
                    self.copy(ui.ctx(), true);
                }
                if ui.add_enabled(has_doc, egui::Button::new("複製      Ctrl+C")).clicked() {
                    self.copy(ui.ctx(), false);
                }
                if ui.add_enabled(has_doc, egui::Button::new("全選      Ctrl+A")).clicked() {
                    if let Some(d) = self.doc.as_mut() {
                        d.select_all();
                    }
                }
                ui.separator();
                if ui.add_enabled(has_doc, egui::Button::new("搜尋…    Ctrl+F")).clicked() {
                    self.open_prompt(PromptKind::Find);
                }
                if ui.add_enabled(has_doc, egui::Button::new("找下一個  F3")).clicked() {
                    self.find_dir(false);
                }
                if ui.add_enabled(has_doc, egui::Button::new("找上一個  Shift+F3")).clicked() {
                    self.find_dir(true);
                }
                if ui.add_enabled(has_doc, egui::Button::new("搜尋全部…  Ctrl+Shift+F")).clicked() {
                    self.open_find_all();
                }
                if ui.add_enabled(has_doc, egui::Button::new("跳至行…  Ctrl+G")).clicked() {
                    self.open_prompt(PromptKind::Goto);
                }
            });
            ui.menu_button("檢視", |ui| {
                if ui.button("放大字型  Ctrl++").clicked() {
                    self.font_size = (self.font_size + 1.0).min(48.0);
                }
                if ui.button("縮小字型  Ctrl+-").clicked() {
                    self.font_size = (self.font_size - 1.0).max(8.0);
                }
                ui.separator();
                ui.checkbox(&mut self.highlight, "標亮搜尋字串");
                let mut hex_on = self.hex_mode;
                if ui.checkbox(&mut hex_on, "二進位模式  Ctrl+B").clicked() {
                    self.toggle_hex();
                }
            });
            if ui.button("關於").clicked() {
                self.about_open = true;
            }
        });
    }

    fn prompt_bar(&mut self, ui: &mut egui::Ui) {
        let Some(kind) = self.prompt else { return };
        ui.horizontal(|ui| {
            ui.label(match (kind, self.hex_mode) {
                (PromptKind::Find, _) => "搜尋:",
                (PromptKind::Goto, false) => "跳至行號 (或 50%):",
                (PromptKind::Goto, true) => "跳至位移 (十進位、0x1A2B 或 50%):",
            });
            let r = ui.add(egui::TextEdit::singleline(&mut self.prompt_text).desired_width(320.0));
            if std::mem::take(&mut self.focus_prompt) {
                r.request_focus();
            }
            let (enter, shift) = ui.input(|i| (i.key_pressed(Key::Enter), i.modifiers.shift));
            let enter = r.lost_focus() && enter;
            let mut go = false;
            if kind == PromptKind::Find {
                if let Some(d) = self.doc.as_mut() {
                    ui.checkbox(&mut d.search_hex, "十六進位").on_hover_text("以位元組搜尋，例如 FF D8 FF");
                    let hex = d.search_hex;
                    ui.add_enabled(!hex, egui::Checkbox::new(&mut d.match_case, "大小寫需一致"))
                        .on_hover_text("不勾選時英文字母不分大小寫")
                        .on_disabled_hover_text("十六進位搜尋一律完全相同");
                }
                // 方向切換：Enter 依目前方向搜尋，Shift+Enter 反向
                if ui.selectable_label(self.search_up, "▲ 向上").on_hover_text("向上搜尋").clicked() {
                    self.search_up = true;
                }
                if ui.selectable_label(!self.search_up, "▼ 向下").on_hover_text("向下搜尋").clicked() {
                    self.search_up = false;
                }
                ui.separator();
                if ui.button("上一個").on_hover_text("Shift+F3").clicked() {
                    self.search_up = true;
                    go = true;
                }
                if ui.button("下一個").on_hover_text("F3").clicked() {
                    self.search_up = false;
                    go = true;
                }
            } else {
                go = ui.button("跳至").clicked();
            }
            if close_button(ui).on_hover_text("關閉 (Esc)").clicked() {
                self.prompt = None;
                self.focus_editor = true;
            } else if enter && kind == PromptKind::Find && shift {
                // Shift+Enter：反方向找一次，不改變選定的方向
                let saved = self.search_up;
                self.search_up = !saved;
                self.run_prompt();
                self.search_up = saved;
            } else if enter || go {
                self.run_prompt();
            }
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let Some(d) = &self.doc else {
                ui.label(&self.msg);
                return;
            };
            if let Some(j) = &self.saving {
                let text = if j.cancelled() {
                    "取消中…".to_string()
                } else if j.syncing() {
                    "寫入磁碟中…".to_string()
                } else {
                    format!("儲存中 {:.0}%", j.progress() * 100.0)
                };
                ui.add(egui::ProgressBar::new(j.progress()).desired_width(160.0).text(text));
                if !j.syncing() && !j.cancelled() && ui.button("取消儲存").clicked() {
                    j.cancel();
                }
                ui.separator();
            }
            if self.hex_mode {
                ui.label(self.hex.status(d));
            } else {
                let line = d.buf.line_of(d.cursor).map_or("?".into(), |l| (l + 1).to_string());
                let total = d.buf.line_count().map_or("?".into(), |n| n.to_string());
                let cls = d.line_start(d.cursor);
                ui.label(format!("行 {line} / {total}   欄 {}", d.col_of(cls, d.cursor) + 1));
            }
            if let Some((s, e)) = d.selection() {
                ui.separator();
                ui.label(format!("已選取 {}", human(e - s)));
            }
            ui.separator();
            ui.label(human(d.buf.len()));
            ui.separator();
            if self.hex_mode {
                ui.label("二進位");
            } else {
                ui.label(if d.newline == b"\r\n" { "CRLF" } else { "LF" });
                ui.separator();
                ui.label("UTF-8");
            }
            if let Some(p) = d.buf.index_progress() {
                ui.separator();
                ui.add(egui::ProgressBar::new(p as f32).desired_width(120.0).text(format!("建立行索引 {:.0}%", p * 100.0)));
            }
            if !self.msg.is_empty() {
                ui.separator();
                ui.label(&self.msg);
            }
        });
    }

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        if self.pending.is_none() {
            return;
        }
        let mut choice = None; // Some(true) = 儲存, Some(false) = 不儲存
        let mut cancel = false;
        let name = self.doc.as_ref().map_or(String::new(), |d| d.name.clone());
        let resp = egui::Modal::new(egui::Id::unique("confirm")).show(ctx, |ui| {
            ui.set_width(320.0);
            ui.heading("尚未儲存");
            ui.label(format!("「{name}」有未儲存的修改，要先儲存嗎？"));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("儲存").clicked() {
                    choice = Some(true);
                }
                if ui.button("不儲存").clicked() {
                    choice = Some(false);
                }
                if ui.button("取消").clicked() {
                    cancel = true;
                }
            });
        });
        if cancel || resp.should_close() {
            self.pending = None;
            return;
        }
        let Some(save) = choice else { return };
        if save {
            self.save(false);
            // 背景存檔：成功後才執行開檔 / 關閉；沒有開始（例如空間不足）就放棄
            self.after_save = if self.saving.is_some() { self.pending.take() } else { None };
            self.pending = None;
            return;
        }
        if let Some(p) = self.pending.take() {
            self.run_pending(p, ctx);
        }
    }

    fn run_pending(&mut self, p: Pending, ctx: &egui::Context) {
        match p {
            Pending::Open(p) => self.open_path(p),
            Pending::Quit => {
                self.allow_close = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
    }

    /// 背景存檔寫完時，在主執行緒取代原檔
    fn poll_save(&mut self, ctx: &egui::Context) {
        let Some(job) = self.saving.as_mut() else { return };
        let Some(r) = job.poll() else {
            ctx.request_repaint_after(Duration::from_millis(50));
            return;
        };
        let started = job.started();
        self.saving = None;
        // 存檔期間開始的搜尋全部持有舊檔的 mmap，取代原檔前必須停止
        let stopped = self.stop_find_job();
        let Some(d) = self.doc.as_mut() else { return };
        // 用開始存檔當下的「保留 .bak」設定
        let keep_bak = self.save_keep_bak;
        let r = r.map(|mut w| {
            w.keep_bak = keep_bak;
            w
        });
        let mut res = d.finish_save(r, started, false);
        // 可能只是無法保留原檔的屬性：詢問後以「不保留屬性」重試（暫存檔已寫好，不必重寫）
        if let Err(crate::doc::SaveFail { msg, retry: Some(w) }) = res {
            let go = rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Warning)
                .set_title("BigEdit")
                .set_description(format!(
                    "無法取代原檔：{}\n\n可能是無法保留原檔的屬性（權限、擁有者等設定）。\n\
                     仍要儲存嗎？新檔案會改用資料夾的預設權限。",
                    msg.trim_start_matches("儲存失敗: ")
                ))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            res = if go == rfd::MessageDialogResult::Yes {
                d.finish_save(Ok(w), started, true)
            } else {
                w.discard();
                Err(crate::doc::SaveFail { msg: "已取消儲存，檔案未變更".into(), retry: None })
            };
        }
        match res.map_err(|f| f.msg) {
            Ok(m) => {
                self.msg = m;
                if self.save_stopped_search || stopped {
                    self.msg.push_str("（已停止進行中的搜尋全部）");
                }
                if let Some(p) = self.after_save.take() {
                    self.run_pending(p, ctx);
                }
            }
            Err(e) => {
                self.msg = e;
                if self.after_save.take().is_some() {
                    self.msg.push_str("。未儲存成功，已取消後續動作");
                }
            }
        }
    }

    fn about_dialog(&mut self, ctx: &egui::Context) {
        if !self.about_open {
            return;
        }
        let tex = self
            .icon_tex
            .get_or_insert_with(|| {
                let icon = eframe::icon_data::from_png_bytes(ICON_PNG).expect("icon.png");
                let img = egui::ColorImage::from_rgba_unmultiplied([icon.width as usize, icon.height as usize], &icon.rgba);
                ctx.load_texture("app-icon", img, egui::TextureOptions::LINEAR)
            })
            .clone();
        let mut close = false;
        let resp = egui::Modal::new(egui::Id::unique("about")).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.vertical_centered(|ui| {
                ui.add_space(4.0);
                ui.add(egui::Image::new(&tex).fit_to_exact_size(vec2(72.0, 72.0)));
                ui.add_space(4.0);
                ui.heading("BigEdit");
                ui.label(format!("版本 {VERSION}"));
                ui.add_space(8.0);
                ui.label("大檔案文字 / 二進位編輯器");
                ui.add_space(8.0);
                ui.label(egui::RichText::new("使用 Rust 與 egui 製作").weak());
                ui.add_space(8.0);
                if ui.button("  確定  ").clicked() {
                    close = true;
                }
            });
        });
        if close || resp.should_close() {
            self.about_open = false;
            self.focus_editor = true;
        }
    }

    // ---------- 文字區 ----------

    fn editor(&mut self, ui: &mut egui::Ui) {
        let rect = ui.available_rect_before_wrap();
        let resp = ui.allocate_rect(rect, Sense::click_and_drag());
        let id = resp.id;
        let ctx = ui.ctx().clone();
        let painter = ui.painter_at(rect);
        let visuals = ui.visuals().clone();
        painter.rect_filled(rect, 0.0, visuals.extreme_bg_color);

        let Some(d) = self.doc.as_mut() else {
            painter.text(rect.center(), Align2::CENTER_CENTER, "拖放檔案到這裡，或按 Ctrl+O 開啟", FontId::proportional(18.0), visuals.weak_text_color());
            return;
        };

        let needle = if self.highlight { search_needle(d) } else { None };
        let font = FontId::monospace(self.font_size);
        let (char_w, line_h) = ctx.fonts_mut(|f| (f.glyph_width(&font, '0'), f.row_height(&font)));
        let digits = d.buf.line_count().map_or(0, |n| n.to_string().len().max(3));
        let gutter_w = if digits > 0 { digits as f32 * char_w + 2.0 * PAD_X } else { 0.0 };
        let sb_rect = Rect::from_min_max(pos2(rect.right() - SCROLLBAR_W, rect.top()), rect.right_bottom());
        let text_rect = Rect::from_min_max(pos2(rect.left() + gutter_w + PAD_X, rect.top()), pos2(sb_rect.left(), rect.bottom()));
        self.rows = ((rect.height() / line_h).floor() as usize).max(1);
        self.cols = ((text_rect.width() / char_w).floor() as usize).max(1);
        let rows = self.rows;

        // ---- 焦點 ----
        if resp.clicked() || resp.drag_started() || std::mem::take(&mut self.focus_editor) {
            resp.request_focus();
        }
        ctx.memory_mut(|m| {
            m.set_focus_lock_filter(id, EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: false })
        });
        let focused = resp.has_focus();

        // ---- 鍵盤 / 文字輸入 ----
        if focused {
            let events = ctx.input(|i| i.events.clone());
            for ev in events {
                match ev {
                    Event::Text(t) if !t.is_empty() => {
                        d.insert(t.as_bytes());
                        self.follow = 1;
                    }
                    Event::Paste(t) => {
                        let b = normalize_newlines(&t, d.newline);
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
                        Some(Err(m)) => self.msg = m,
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

        // ---- 滑鼠滾輪 ----
        if resp.hovered() {
            let delta = ctx.input(|i| i.smooth_scroll_delta);
            if delta.y != 0.0 {
                self.wheel_acc -= delta.y / line_h;
                let n = self.wheel_acc.trunc();
                if n != 0.0 {
                    self.top = d.move_lines(d.line_start(self.top.min(d.buf.len())), n as i64);
                    self.wheel_acc -= n;
                }
            }
            if delta.x != 0.0 {
                let c = (self.col_off as f32 - delta.x / char_w).max(0.0);
                self.col_off = c.round() as usize;
            }
        }

        // ---- 捲軸 ----
        let len = d.buf.len();
        let total_lines = d.buf.line_count();
        let track_h = sb_rect.height();
        let thumb_h = match total_lines {
            Some(n) if n > 0 => (track_h * rows as f32 / n as f32).clamp(24.0, track_h),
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

        self.top = d.line_start(self.top.min(len));

        // ---- 滑鼠點擊 / 拖曳選取 ----
        let lines = visible_lines(d, self.top, rows);
        let on_sb = ctx.input(|i| i.pointer.press_origin()).is_some_and(|p| sb_rect.contains(p));
        if !on_sb && (resp.is_pointer_button_down_on() || resp.drag_started()) {
            if let Some(p) = resp.interact_pointer_pos() {
                let pressed = ctx.input(|i| i.pointer.primary_pressed());
                let shift = ctx.input(|i| i.modifiers.shift);
                // 拖出上下邊界時自動捲動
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
                d.want_col = None;
                d.break_undo_group();
                self.follow = 1;
            }
        }
        if resp.double_clicked() {
            select_word(d);
        }

        // ---- 讓游標保持可見 ----
        match std::mem::take(&mut self.follow) {
            0 => {}
            mode => {
                let cls = d.line_start(d.cursor);
                if mode == 2 {
                    if !lines.contains(&cls) || lines.len() < rows {
                        self.top = d.move_lines(cls, -(rows as i64 / 3));
                    }
                } else if cls < self.top {
                    self.top = cls;
                } else if !visible_lines(d, self.top, rows).contains(&cls) {
                    self.top = d.move_lines(cls, -(rows as i64 - 1));
                }
                let cx = d.col_of(cls, d.cursor) + self.preedit.chars().count() * 2;
                let margin = (self.cols / 6).min(8);
                if cx < self.col_off + margin.min(self.col_off) {
                    self.col_off = cx.saturating_sub(margin);
                } else if cx + margin >= self.col_off + self.cols {
                    self.col_off = cx + margin + 1 - self.cols.min(cx + margin + 1);
                }
            }
        }

        // ---- 繪製 ----
        let lines = visible_lines(d, self.top, rows);
        let first_line = d.buf.line_of(self.top);
        let cls = d.line_start(d.cursor);
        let sel = d.selection();
        let text_color = visuals.text_color();
        let weak = visuals.weak_text_color();
        let sel_color = visuals.selection.bg_fill;
        let col_x = |col: usize| text_rect.left() + (col as f32 - self.col_off as f32) * char_w;

        if gutter_w > 0.0 {
            painter.rect_filled(
                Rect::from_min_max(rect.left_top(), pos2(rect.left() + gutter_w, rect.bottom())),
                0.0,
                visuals.faint_bg_color,
            );
        }
        let text_painter = painter.with_clip_rect(text_rect);
        let mut cursor_pos = None;
        for (r, &ls) in lines.iter().enumerate() {
            let y = rect.top() + r as f32 * line_h;
            let le = d.line_end(ls);
            if ls == cls {
                text_painter.rect_filled(
                    Rect::from_min_size(pos2(text_rect.left(), y), vec2(text_rect.width(), line_h)),
                    0.0,
                    visuals.faint_bg_color,
                );
            }
            // 畫面範圍內這一行的位元組（標亮與文字共用）
            let need = ((self.col_off + self.cols) as u64 * 4 + 16).min(MAX_LINE_READ);
            let bytes = d.buf.read(ls, le.min(ls + need));
            // 搜尋字串標亮（畫在選取之下）
            if let Some(nd) = &needle {
                for (c0, c1) in match_cols(&bytes, nd) {
                    let r = Rect::from_min_max(pos2(col_x(c0), y), pos2(col_x(c1), y + line_h));
                    text_painter.rect_filled(r, 2.0, HIGHLIGHT);
                }
            }
            // 選取
            if let Some((s, e)) = sel {
                let next = d.next_line(ls).unwrap_or(len);
                if s < next.max(le + 1) && e > ls {
                    let c0 = if s <= ls { 0 } else { d.col_of(ls, s.min(le)) };
                    let c1 = if e > le { d.col_of(ls, le) + 1 } else { d.col_of(ls, e) };
                    let r = Rect::from_min_max(pos2(col_x(c0), y), pos2(col_x(c1), y + line_h));
                    text_painter.rect_filled(r, 0.0, sel_color);
                }
            }
            // 行號
            if let Some(fl) = first_line {
                painter.text(
                    pos2(rect.left() + gutter_w - PAD_X, y),
                    Align2::RIGHT_TOP,
                    (fl + r as u64 + 1).to_string(),
                    font.clone(),
                    if ls == cls { text_color } else { weak },
                );
            }
            // 文字
            paint_line(&text_painter, &bytes, self.col_off, self.cols, text_rect.left(), y, char_w, &font, text_color, weak);
            if ls == cls {
                cursor_pos = Some(pos2(col_x(d.col_of(ls, d.cursor)), y));
            }
        }

        // 游標與輸入法組字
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

        // 捲軸外觀
        painter.rect_filled(sb_rect, 0.0, visuals.faint_bg_color);
        if len > 0 {
            let frac = self.top as f32 / len as f32;
            let y = sb_rect.top() + frac * (track_h - thumb_h);
            let thumb = Rect::from_min_size(pos2(sb_rect.left() + 3.0, y), vec2(SCROLLBAR_W - 6.0, thumb_h));
            let c = if sb_resp.hovered() || sb_resp.dragged() { visuals.widgets.hovered.bg_fill } else { visuals.widgets.inactive.bg_fill };
            painter.rect_filled(thumb, 4.0, c);
        }
    }
}

/// 搜尋字串標亮的底色（半透明琥珀色，淺色 / 深色主題都看得清楚）
pub(crate) const HIGHLIGHT: Color32 = Color32::from_rgba_premultiplied(90, 70, 0, 90);

/// 搜尋列 / 搜尋全部面板的底色：淺色主題為淡米黃，深色主題為暗褐色，與編輯區區隔
fn search_frame(style: &egui::Style) -> egui::Frame {
    let fill = if style.visuals.dark_mode { Color32::from_rgb(56, 50, 36) } else { Color32::from_rgb(246, 238, 210) };
    egui::Frame::side_top_panel(style).fill(fill)
}

/// 目前要標亮的搜尋字串（上次搜尋的條件；十六進位搜尋時為解析後的位元組）
pub(crate) fn search_needle(d: &Doc) -> Option<Pattern> {
    if d.last_search.trim().is_empty() {
        return None;
    }
    d.search_pattern().ok().filter(|p| !p.is_empty())
}

/// 一行（的可見部分）中所有符合處的顯示欄位範圍 [起, 迄)。只走訪一次這一行的位元組
fn match_cols(bytes: &[u8], needle: &Pattern) -> Vec<(usize, usize)> {
    let starts = needle.find_iter(bytes);
    if starts.is_empty() {
        return Vec::new();
    }
    let n = needle.len();
    let mut pts: Vec<usize> = starts.iter().flat_map(|&s| [s, s + n]).collect();
    pts.sort_unstable();
    pts.dedup();
    let mut cols = Vec::with_capacity(pts.len());
    let (mut col, mut i) = (0, 0);
    for &p in &pts {
        while i < p && i < bytes.len() {
            let (c, l) = decode(bytes, i);
            col += char_width(c, col);
            i += l;
        }
        cols.push(col);
    }
    let col_at = |p: usize| cols[pts.binary_search(&p).unwrap()];
    starts.iter().map(|&s| (col_at(s), col_at(s + n))).collect()
}

/// 關閉按鈕：自己畫 X，不用「✖」字元（該字元來自後備字型，基準線不同會偏上）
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

/// 處理編輯區的按鍵；游標或內容改變時回傳 true
fn handle_key(d: &mut Doc, key: Key, m: Modifiers, rows: usize, top: &mut u64) -> bool {
    let (shift, cmd) = (m.shift, m.command);
    let page = rows.saturating_sub(1).max(1) as i64;
    if !matches!(key, Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown) {
        d.want_col = None;
    }
    match key {
        Key::ArrowLeft => match d.selection() {
            Some((s, _)) if !shift => d.set_cursor(s, false),
            _ => d.set_cursor(d.prev_char(d.cursor), shift),
        },
        Key::ArrowRight => match d.selection() {
            Some((_, e)) if !shift => d.set_cursor(e, false),
            _ => d.set_cursor(d.next_char(d.cursor), shift),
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
        Key::End if cmd => d.set_cursor(d.buf.len(), shift),
        Key::Home => d.set_cursor(d.line_start(d.cursor), shift),
        Key::End => d.set_cursor(d.line_end(d.cursor), shift),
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
        Key::Escape => d.anchor = None,
        _ => return false,
    }
    true
}

/// 從 top 開始最多 rows 行的行首位移
fn visible_lines(d: &Doc, top: u64, rows: usize) -> Vec<u64> {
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
fn pos_to_offset(d: &Doc, lines: &[u64], p: Pos2, top_y: f32, text_x: f32, line_h: f32, char_w: f32, col_off: usize) -> u64 {
    if p.y < top_y {
        return lines.first().copied().map_or(0, |ls| d.offset_at_col(ls, 0));
    }
    let row = ((p.y - top_y) / line_h).floor() as usize;
    let Some(&ls) = lines.get(row).or(lines.last()) else { return 0 };
    if row >= lines.len() && d.next_line(ls).is_none() {
        return d.buf.len();
    }
    let col = ((p.x - text_x) / char_w + 0.5).max(0.0) as usize + col_off;
    d.offset_at_col(ls, col)
}

/// 雙擊：選取游標所在的單字（英數字底線，或連續的非 ASCII 字元）
fn select_word(d: &mut Doc) {
    let ls = d.line_start(d.cursor);
    let le = d.line_end(d.cursor);
    let a = ls.max(d.cursor.saturating_sub(4096));
    let bytes = d.buf.read(a, le.min(d.cursor + 4096));
    let class = |c: Option<char>| match c {
        Some(c) if c.is_alphanumeric() && c.is_ascii() || c == '_' => 1,
        Some(c) if c.is_whitespace() => 0,
        Some(c) if !c.is_ascii() && c.is_alphanumeric() => 3,
        _ => 2,
    };
    // 拆成字元
    let mut chars = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let (c, l) = decode(&bytes, i);
        chars.push((a + i as u64, a + (i + l) as u64, class(c)));
        i += l;
    }
    let Some(k) = chars.iter().position(|&(s, e, _)| s <= d.cursor && d.cursor < e).or(chars.len().checked_sub(1)) else { return };
    let cl = chars[k].2;
    let mut s = k;
    while s > 0 && chars[s - 1].2 == cl {
        s -= 1;
    }
    let mut e = k;
    while e + 1 < chars.len() && chars[e + 1].2 == cl {
        e += 1;
    }
    d.anchor = Some(chars[s].0);
    d.cursor = chars[e].1;
}

/// 畫一行文字：ASCII 合併成一段畫，其餘字元逐字放在欄位格線上，確保和游標位置一致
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
) {
    let end = col_off + cols + 1;
    let mut run = String::new();
    let mut run_col = 0;
    let flush = |run: &mut String, run_col: usize| {
        if !run.is_empty() {
            let x = x0 + (run_col - col_off) as f32 * char_w;
            p.text(pos2(x, y), Align2::LEFT_TOP, std::mem::take(run), font.clone(), color);
        }
    };
    let (mut col, mut i) = (0, 0);
    while i < bytes.len() && col < end {
        let (c, l) = decode(bytes, i);
        let cw = char_width(c, col);
        if col >= col_off {
            match c {
                Some(ch) if ch.is_ascii() && !ch.is_control() => {
                    if run.is_empty() {
                        run_col = col;
                    }
                    run.push(ch);
                }
                Some('\t') => flush(&mut run, run_col),
                other => {
                    flush(&mut run, run_col);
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
    flush(&mut run, run_col);
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if let Some(d) = self.doc.as_mut() {
            d.buf.refresh_lines();
        }

        // 拖放開檔
        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
        if let Some(p) = dropped {
            self.request_open(p);
        }

        self.poll_save(&ctx);

        // 關閉視窗前確認；存檔中則等存完再關
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close {
            if self.saving.is_some() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.after_save = Some(Pending::Quit);
                self.msg = "儲存完成後關閉…".into();
            } else if self.is_dirty() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.pending = Some(Pending::Quit);
            }
        }

        if self.pending.is_none() && !self.about_open {
            self.shortcuts(&ctx);
        }

        let title = match &self.doc {
            Some(d) => format!("{}{} - BigEdit", if d.buf.is_dirty() { "● " } else { "" }, d.name),
            None => "BigEdit".into(),
        };
        if title != self.title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }

        egui::Panel::top("menu").show(ui, |ui| self.menu(ui));
        if self.prompt.is_some() {
            egui::Panel::top("prompt").frame(search_frame(ui.style())).show(ui, |ui| self.prompt_bar(ui));
        }
        egui::Panel::bottom("status").show(ui, |ui| self.status_bar(ui));
        if self.find_all.open {
            let mut action = None;
            egui::Panel::bottom("find_all")
                .frame(search_frame(ui.style()))
                .resizable(true)
                .default_size(240.0)
                .min_size(120.0)
                .show(ui, |ui| {
                    if let Some(d) = &self.doc {
                        action = self.find_all.show(ui, d, self.hex_mode);
                    }
                });
            match (action, self.doc.as_mut()) {
                (Some(findall::Action::Jump { at, len }), Some(d)) => {
                    let l = d.buf.len();
                    d.anchor = Some(at.min(l));
                    d.cursor = (at + len).min(l);
                    d.want_col = None;
                    d.break_undo_group();
                    self.follow = 2;
                    self.focus_editor = true;
                }
                (Some(findall::Action::SetSearch { text, hex, match_case }), Some(d)) => {
                    d.last_search = text;
                    d.search_hex = hex;
                    d.match_case = match_case;
                }
                _ => {}
            }
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| match self.doc.as_mut() {
            Some(d) if self.hex_mode => {
                let nd = if self.highlight { search_needle(d) } else { None };
                self.hex.show(ui, d, self.font_size, &mut self.follow, &mut self.focus_editor, &mut self.msg, nd.as_ref())
            }
            _ => self.editor(ui),
        });
        self.confirm_dialog(&ctx);
        self.about_dialog(&ctx);

        if self.doc.as_ref().is_some_and(|d| d.buf.index_progress().is_some()) {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }
}

pub fn run(path: Option<PathBuf>) -> io::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("BigEdit")
            .with_inner_size([1100.0, 720.0])
            .with_drag_and_drop(true)
            .with_icon(
                eframe::icon_data::from_png_bytes(ICON_PNG)
                    .expect("內嵌的 icon.png 無法解碼"),
            ),
        ..Default::default()
    };
    eframe::run_native(
        "BigEdit",
        options,
        Box::new(|cc| {
            load_cjk_font(&cc.egui_ctx);
            Ok(Box::new(App::new(path)))
        }),
    )
    .map_err(|e| io::Error::other(e.to_string()))
}

#[cfg(test)]
mod tests {
    use crate::pattern::Pattern;

    fn match_cols(bytes: &[u8], needle: &[u8]) -> Vec<(usize, usize)> {
        super::match_cols(bytes, &Pattern::exact(needle))
    }

    #[test]
    fn match_cols_handles_wide_chars_tabs_and_overlap() {
        assert_eq!(match_cols(b"ab KEY cd KEY", b"KEY"), vec![(3, 6), (10, 13)]);
        // 中文佔 2 欄
        assert_eq!(match_cols("中文KEY".as_bytes(), b"KEY"), vec![(4, 7)]);
        assert_eq!(match_cols("中文測試中文".as_bytes(), "中文".as_bytes()), vec![(0, 4), (8, 12)]);
        // Tab 對齊到 4 欄
        assert_eq!(match_cols(b"a\tKEY", b"KEY"), vec![(4, 7)]);
        // 重疊的符合處：和 Notepad++ 一樣取不重疊的
        assert_eq!(match_cols(b"aaaa", b"aa"), vec![(0, 2), (2, 4)]);
        assert!(match_cols(b"nothing", b"KEY").is_empty());
        // 不分大小寫
        assert_eq!(super::match_cols("中Key kEY".as_bytes(), &Pattern::new(b"KEY", false)), vec![(2, 5), (6, 9)]);
    }
}
