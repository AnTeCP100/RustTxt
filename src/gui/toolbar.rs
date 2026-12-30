//! Toolbar: icon buttons with tooltips (shared by normal and compare mode).

use crate::i18n::tr;
use crate::trf;
use super::*;
use super::icons;

const ICON_SIZE: f32 = 17.0;

/// Icon button; `selected` shows a toggle as pressed.
pub(crate) fn tool_button(ui: &mut egui::Ui, icon: &str, tip: &str, enabled: bool, selected: bool) -> egui::Response {
    let b = icon_button(ui, icon, selected);
    ui.add_enabled(enabled, b).on_hover_text(tip).on_disabled_hover_text(tip)
}

/// Icon button widget; a pressed toggle gets a neutral sunken fill instead of the selection color
fn icon_button<'a>(ui: &egui::Ui, icon: &str, selected: bool) -> egui::Button<'a> {
    let b = egui::Button::new(egui::RichText::new(icon).size(ICON_SIZE)).frame_when_inactive(selected).min_size(vec2(28.0, 26.0));
    if !selected {
        return b;
    }
    let (fill, line) = if ui.visuals().dark_mode {
        (Color32::from_white_alpha(28), Color32::from_white_alpha(70))
    } else {
        (Color32::from_black_alpha(22), Color32::from_black_alpha(60))
    };
    b.fill(fill).stroke(Stroke::new(1.0, line))
}

impl App {
    /// Font size: smaller | size (click resets) | larger
    fn zoom_controls(&mut self, ui: &mut egui::Ui) {
        if tool_button(ui, icons::MAGNIFYING_GLASS_MINUS, tr("縮小字型 (Ctrl+- / Ctrl+滾輪)"), self.font_size > 8.0, false).clicked() {
            self.zoom(-1.0);
        }
        let default = crate::settings::Settings::default().font_size;
        let label = egui::Button::new(format!("{:.0}", self.font_size)).frame_when_inactive(false).min_size(vec2(28.0, 26.0));
        if ui.add(label).on_hover_text(trf!("字型大小，按一下恢復為 {default}", default = format!("{:.0}", default))).clicked() {
            self.font_size = default;
        }
        if tool_button(ui, icons::MAGNIFYING_GLASS_PLUS, tr("放大字型 (Ctrl++ / Ctrl+滾輪)"), self.font_size < 48.0, false).clicked() {
            self.zoom(1.0);
        }
    }
    /// Compare toolbar row 1: files, edit, view, search, close
    fn compare_toolbar(&mut self, ui: &mut egui::Ui) {
        let merging = self.merging();
        if !merging {
            if tool_button(ui, icons::GIT_DIFF, tr("比對多個檔案…（2 或 3 個）"), true, false).clicked() {
                self.compare_dialog();
            }
            if tool_button(ui, icons::ARROWS_CLOCKWISE, tr("重新載入所有檔案"), true, false).clicked() {
                self.cmp_reload();
            }
            if tool_button(ui, icons::ARROWS_LEFT_RIGHT, tr("左右互換（最左與最右的欄）"), true, false).clicked() {
                self.cmp_swap();
            }
        }
        if tool_button(ui, icons::FLOPPY_DISK, tr("儲存目前的欄 (Ctrl+S)"), true, false).clicked() {
            self.cmp_save(false);
        }
        ui.separator();
        if tool_button(ui, icons::ARROW_COUNTER_CLOCKWISE, tr("復原 (Ctrl+Z)"), true, false).clicked() {
            self.undo(false);
        }
        if tool_button(ui, icons::ARROW_CLOCKWISE, tr("重做 (Ctrl+Y)"), true, false).clicked() {
            self.undo(true);
        }
        ui.separator();
        let three = self.compare.as_ref().is_some_and(|c| c.pane_count() == 3);
        if !merging && tool_button(ui, icons::COLUMNS, tr("三欄比對（左｜中｜右，以中間為基準）"), true, three).clicked() {
            self.cmp_set_three(!three);
        }
        let can_bin = self.compare.as_ref().is_some_and(|c| c.file_pair().is_some());
        if !merging && tool_button(ui, icons::BINARY, tr("二進位比對 (Ctrl+B)：左右兩欄都開啟檔案時可用"), can_bin, false).clicked() {
            self.toggle_bin_compare();
        }
        if tool_button(ui, icons::LIST_NUMBERS, tr("行號"), true, self.cmp_line_numbers).clicked() {
            self.cmp_line_numbers = !self.cmp_line_numbers;
        }
        ui.separator();
        if tool_button(ui, icons::MAGNIFYING_GLASS, tr("在目前的欄搜尋 (Ctrl+F)"), true, false).clicked() {
            self.open_prompt(PromptKind::Find);
        }
        ui.separator();
        let close_tip = if merging { tr("結束合併（未儲存時會詢問）") } else { tr("關閉比對 (Esc)") };
        if tool_button(ui, icons::X, close_tip, true, false).clicked() {
            self.close_compare();
        }
    }

    /// Compare options: whitespace dropdown and ignore toggles
    fn compare_options(&mut self, ui: &mut egui::Ui) {
        use crate::compare::diff::Whitespace;
        // Whitespace mode: dropdown under an icon button
        let mut o = self.cmp_opts;
        let ws_on = o.whitespace != Whitespace::Compare;
        let ws_btn = icon_button(ui, icons::TEXT_INDENT, ws_on);
        egui::containers::menu::MenuButton::from_button(ws_btn)
            .ui(ui, |ui| {
                ui.radio_value(&mut o.whitespace, Whitespace::Compare, tr("比對空白"));
                ui.radio_value(&mut o.whitespace, Whitespace::Ends, tr("忽略行首、行尾的空白"));
                ui.radio_value(&mut o.whitespace, Whitespace::All, tr("忽略所有空白"));
            })
            .0
            .on_hover_text(tr("空白的比對方式"));
        if tool_button(ui, icons::TEXT_AA, tr("忽略大小寫"), true, o.ignore_case).clicked() {
            o.ignore_case = !o.ignore_case;
        }
        if tool_button(ui, icons::ARROW_ELBOW_DOWN_LEFT, tr("忽略換行符號（CRLF / LF）"), true, o.ignore_eol).clicked() {
            o.ignore_eol = !o.ignore_eol;
        }
        if tool_button(ui, icons::ROWS, tr("忽略空行"), true, o.ignore_blank).clicked() {
            o.ignore_blank = !o.ignore_blank;
        }
        if o != self.cmp_opts {
            self.set_cmp_options(o);
        }
    }

    /// Compare toolbar row 2: zoom, compare options, copy differences, difference navigation (merge mode: conflicts)
    fn compare_toolbar_nav(&mut self, ui: &mut egui::Ui) {
        use super::compare_view::Nav;
        self.zoom_controls(ui);
        ui.separator();
        self.compare_options(ui);
        ui.separator();
        let merge = [
            (icons::ARROW_FAT_RIGHT, tr("目前差異複製到右邊 (Alt+→)"), true, false),
            (icons::ARROW_FAT_LEFT, tr("目前差異複製到左邊 (Alt+←)"), false, false),
            (icons::ARROW_FAT_LINES_RIGHT, tr("全部複製到右邊的欄"), true, true),
            (icons::ARROW_FAT_LINES_LEFT, tr("全部複製到左邊的欄"), false, true),
        ];
        for (icon, tip, to_right, all) in merge {
            if tool_button(ui, icon, tip, true, false).clicked() {
                self.cmp_copy(to_right, all);
            }
        }
        ui.separator();
        let nav = [
            (icons::CARET_DOUBLE_UP, tr("第一個差異 (Alt+Home)"), Nav::First),
            (icons::ARROW_UP, tr("上一個差異 (Alt+↑ / Shift+F7)"), Nav::Prev),
            (icons::ARROW_DOWN, tr("下一個差異 (Alt+↓ / F7)"), Nav::Next),
            (icons::CARET_DOUBLE_DOWN, tr("最後一個差異 (Alt+End)"), Nav::Last),
        ];
        for (icon, tip, n) in nav {
            if tool_button(ui, icon, tip, true, false).clicked() {
                self.cmp_nav(n);
            }
        }
        if self.merging() {
            ui.separator();
            self.merge_controls(ui);
        }
    }


    /// Merge mode: conflict navigation, resolution, finish
    fn merge_controls(&mut self, ui: &mut egui::Ui) {
        use super::compare_view::Pick;
        if ui.button(tr("▲ 上一個衝突")).on_hover_text("Shift+F8").clicked() {
            self.cmp_conflict(false);
        }
        if ui.button(tr("▼ 下一個衝突")).on_hover_text("F8").clicked() {
            self.cmp_conflict(true);
        }
        for (label, tip, pick) in [
            (tr("用左邊"), tr("以左邊（theirs）的內容取代目前的衝突"), Pick::Theirs),
            (tr("用右邊"), tr("以右邊（mine）的內容取代目前的衝突"), Pick::Mine),
            (tr("左＋右"), tr("兩邊都要：左邊在前"), Pick::TheirsMine),
            (tr("右＋左"), tr("兩邊都要：右邊在前"), Pick::MineTheirs),
        ] {
            if ui.button(label).on_hover_text(tip).clicked() {
                self.cmp_resolve(pick);
            }
        }
        if let Some(c) = &self.compare {
            let (n, done) = c.conflict_counts();
            let text = egui::RichText::new(c.merge_status()).strong();
            ui.label(if done < n { text.color(ui.visuals().error_fg_color) } else { text });
        }
        if ui.button(egui::RichText::new(tr("完成並存檔")).strong()).on_hover_text(tr("寫出合併結果並結束")).clicked() {
            self.merge_finish();
        }
    }

    /// Compare options as menu items
    pub(super) fn cmp_option_items(&mut self, ui: &mut egui::Ui) {
        use crate::compare::diff::Whitespace;
        let mut o = self.cmp_opts;
        ui.radio_value(&mut o.whitespace, Whitespace::Compare, tr("比對空白"));
        ui.radio_value(&mut o.whitespace, Whitespace::Ends, tr("忽略行首、行尾的空白"));
        ui.radio_value(&mut o.whitespace, Whitespace::All, tr("忽略所有空白"));
        ui.checkbox(&mut o.ignore_case, tr("忽略大小寫"));
        ui.checkbox(&mut o.ignore_eol, tr("忽略換行符號（CRLF / LF）"));
        ui.checkbox(&mut o.ignore_blank, tr("忽略空行"));
        ui.checkbox(&mut self.cmp_line_numbers, tr("行號"));
        ui.checkbox(&mut self.cmp_syntax, tr("語法上色")).on_hover_text(tr("依副檔名為程式碼上色（差異仍以底色標示）"));
        if o != self.cmp_opts {
            self.set_cmp_options(o);
        }
    }

    pub(super) fn cmp_swap(&mut self) {
        if let Some(c) = self.compare.as_mut() {
            c.swap();
        }
    }

    pub(super) fn cmp_reload(&mut self) {
        if !self.compare.as_mut().is_some_and(|c| c.confirm_discard_all()) {
            return;
        }
        if let Some(Err(e)) = self.compare.as_mut().map(|c| c.reload_all()) {
            self.msg = e;
        } else {
            self.msg = tr("已重新載入").into();
        }
    }

    /// Binary compare toolbar: files, mode, search, navigation, zoom, close
    fn bin_toolbar(&mut self, ui: &mut egui::Ui) {
        use super::compare_view::Nav;
        if tool_button(ui, icons::GIT_DIFF, tr("比對多個檔案…（2 或 3 個）"), true, false).clicked() {
            self.compare_dialog();
        }
        if tool_button(ui, icons::ARROWS_CLOCKWISE, tr("重新載入兩個檔案"), true, false).clicked() {
            self.bin_reload();
        }
        if tool_button(ui, icons::BINARY, tr("二進位比對 (Ctrl+B)：再按一下改回文字比對"), true, true).clicked() {
            self.toggle_bin_compare();
        }
        ui.separator();
        if tool_button(ui, icons::MAGNIFYING_GLASS, tr("在目前的欄搜尋 (Ctrl+F)"), true, false).clicked() {
            self.open_prompt(PromptKind::Find);
        }
        if tool_button(ui, icons::LIST_NUMBERS, tr("跳至位移 (Ctrl+G)"), true, false).clicked() {
            self.open_prompt(PromptKind::Goto);
        }
        ui.separator();
        let nav = [
            (icons::CARET_DOUBLE_UP, tr("第一個差異 (Alt+Home)"), Nav::First),
            (icons::ARROW_UP, tr("上一個差異 (Alt+↑ / Shift+F7)"), Nav::Prev),
            (icons::ARROW_DOWN, tr("下一個差異 (Alt+↓ / F7)"), Nav::Next),
            (icons::CARET_DOUBLE_DOWN, tr("最後一個差異 (Alt+End)"), Nav::Last),
        ];
        for (icon, tip, n) in nav {
            if tool_button(ui, icon, tip, true, false).clicked() {
                self.cmp_nav(n);
            }
        }
        ui.separator();
        self.zoom_controls(ui);
        ui.separator();
        if tool_button(ui, icons::X, tr("關閉比對 (Esc)"), true, false).clicked() {
            self.close_compare();
        }
    }

    pub(super) fn bin_reload(&mut self) {
        if let Some(b) = &self.bin {
            let (paths, titles) = (b.paths(), b.titles());
            self.open_bin(&paths, &titles);
            if self.bin.is_some() {
                self.msg = tr("已重新載入").into();
            }
        }
    }

    pub(super) fn toolbar(&mut self, ui: &mut egui::Ui) {
        let has_doc = !self.tabs.is_empty();
        if self.bin.is_some() {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                self.bin_toolbar(ui);
            });
            return;
        }
        if self.compare.is_some() {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                self.compare_toolbar(ui);
            });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                self.compare_toolbar_nav(ui);
            });
            return;
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if tool_button(ui, icons::FILE_PLUS, tr("新文件 (Ctrl+N)"), true, false).clicked() {
                self.new_tab();
            }
            if tool_button(ui, icons::FOLDER_OPEN, tr("開啟 (Ctrl+O)"), true, false).clicked() {
                self.open_dialog();
            }
            if tool_button(ui, icons::FLOPPY_DISK, tr("儲存 (Ctrl+S)"), has_doc, false).clicked() {
                self.save(false);
            }
            ui.separator();
            if tool_button(ui, icons::ARROW_COUNTER_CLOCKWISE, tr("復原 (Ctrl+Z)"), has_doc, false).clicked() {
                self.undo(false);
            }
            if tool_button(ui, icons::ARROW_CLOCKWISE, tr("重做 (Ctrl+Y)"), has_doc, false).clicked() {
                self.undo(true);
            }
            ui.separator();
            let bin_tip = tr("二進位模式 (Ctrl+B)：以十六進位檢視、搜尋與修改檔案的位元組（左邊位移、中間十六進位、右邊字元），再按一下回到文字模式");
            if tool_button(ui, icons::BINARY, bin_tip, has_doc, self.hex_mode()).clicked() {
                self.toggle_hex();
            }
            if tool_button(ui, icons::GIT_DIFF, tr("比對模式：分別開啟左右兩個檔案"), true, false).clicked() {
                self.enter_compare();
            }
        });
        // Row 2: zoom, search tools
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            self.zoom_controls(ui);
            ui.separator();
            if tool_button(ui, icons::MAGNIFYING_GLASS, tr("搜尋 (Ctrl+F)"), has_doc, false).clicked() {
                self.open_prompt(PromptKind::Find);
            }
            let big = has_doc;
        if tool_button(ui, icons::LIST_MAGNIFYING_GLASS, tr("搜尋全部 (Ctrl+Shift+F)"), big, false)
            .clicked()
        {
                self.open_find_all();
            }
            if tool_button(ui, icons::LIST_NUMBERS, tr("跳至行 (Ctrl+G)"), has_doc, false).clicked() {
                self.open_prompt(PromptKind::Goto);
            }
            if tool_button(ui, icons::HIGHLIGHTER, tr("標亮搜尋字串"), true, self.highlight).clicked() {
                self.highlight = !self.highlight;
            }
            self.syntax_button(ui);
        });
    }

    /// Syntax highlighting of the active editor tab. Small files follow the shared switch (also used by
    /// compare mode); files above AUTO_MAX are turned on per tab; files above HARD_MAX never
    fn syntax_button(&mut self, ui: &mut egui::Ui) {
        use super::ed_syntax::{TabSyntax, AUTO_MAX, HARD_MAX};
        let global = self.cmp_syntax;
        let Some(t) = self.tabs.get(self.active) else {
            tool_button(ui, icons::PALETTE, tr("語法上色"), false, false);
            return;
        };
        let on = t.syntax_wanted(global);
        let (enabled, tip) = match t.editor_len() {
            None if matches!(t.body, Body::Big(_) | Body::Parked(..)) => (false, tr("語法上色：大檔模式不支援").to_string()),
            None => (false, tr("語法上色").to_string()),
            Some(len) if len > HARD_MAX => (false, tr("語法上色：檔案超過 10 MB，不支援").to_string()),
            Some(len) => {
                let mut tip = if len > AUTO_MAX {
                    tr("語法上色（只套用到這個分頁）：檔案超過 5 MB，預設不上色").to_string()
                } else {
                    tr("語法上色（依副檔名，與比對模式共用設定）").to_string()
                };
                match &t.syn {
                    TabSyntax::On(s) => tip.push_str(&trf!("\n語言：{lang}", lang = s.lang())),
                    TabSyntax::NoLang(_) => tip.push_str(tr("\n這個檔案類型沒有對應的語法")),
                    TabSyntax::Off => {}
                }
                (true, tip)
            }
        };
        if tool_button(ui, icons::PALETTE, &tip, enabled, on).clicked() {
            let per_tab = t.syn_on.is_some() || t.editor_len().is_some_and(|len| len > AUTO_MAX);
            if per_tab {
                let i = self.active;
                self.tabs[i].syn_on = Some(!on);
            } else {
                self.cmp_syntax = !self.cmp_syntax;
            }
        }
    }
}
