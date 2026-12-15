//! Toolbar: icon buttons with tooltips (shared by normal and compare mode).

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
        if tool_button(ui, icons::MAGNIFYING_GLASS_MINUS, "縮小字型 (Ctrl+- / Ctrl+滾輪)", self.font_size > 8.0, false).clicked() {
            self.zoom(-1.0);
        }
        let default = crate::settings::Settings::default().font_size;
        let label = egui::Button::new(format!("{:.0}", self.font_size)).frame_when_inactive(false).min_size(vec2(28.0, 26.0));
        if ui.add(label).on_hover_text(format!("字型大小，按一下恢復為 {default:.0}")).clicked() {
            self.font_size = default;
        }
        if tool_button(ui, icons::MAGNIFYING_GLASS_PLUS, "放大字型 (Ctrl++ / Ctrl+滾輪)", self.font_size < 48.0, false).clicked() {
            self.zoom(1.0);
        }
    }
    /// Compare toolbar row 1: files, edit, options, view, zoom, close
    fn compare_toolbar(&mut self, ui: &mut egui::Ui) {
        use crate::compare::diff::Whitespace;
        let merging = self.merging();
        if !merging {
            if tool_button(ui, icons::GIT_DIFF, "比對多個檔案…（2 或 3 個）", true, false).clicked() {
                self.compare_dialog();
            }
            if tool_button(ui, icons::ARROWS_CLOCKWISE, "重新載入所有檔案", true, false).clicked() {
                self.cmp_reload();
            }
            if tool_button(ui, icons::ARROWS_LEFT_RIGHT, "左右互換（最左與最右的欄）", true, false).clicked() {
                self.cmp_swap();
            }
        }
        if tool_button(ui, icons::FLOPPY_DISK, "儲存目前的欄 (Ctrl+S)", true, false).clicked() {
            self.cmp_save(false);
        }
        ui.separator();
        if tool_button(ui, icons::ARROW_COUNTER_CLOCKWISE, "復原 (Ctrl+Z)", true, false).clicked() {
            self.undo(false);
        }
        if tool_button(ui, icons::ARROW_CLOCKWISE, "重做 (Ctrl+Y)", true, false).clicked() {
            self.undo(true);
        }
        ui.separator();
        // Whitespace mode: dropdown under an icon button
        let mut o = self.cmp_opts;
        let ws_on = o.whitespace != Whitespace::Compare;
        let ws_btn = icon_button(ui, icons::TEXT_INDENT, ws_on);
        egui::containers::menu::MenuButton::from_button(ws_btn)
            .ui(ui, |ui| {
                ui.radio_value(&mut o.whitespace, Whitespace::Compare, "比對空白");
                ui.radio_value(&mut o.whitespace, Whitespace::Ends, "忽略行首、行尾的空白");
                ui.radio_value(&mut o.whitespace, Whitespace::All, "忽略所有空白");
            })
            .0
            .on_hover_text("空白的比對方式");
        if tool_button(ui, icons::TEXT_AA, "忽略大小寫", true, o.ignore_case).clicked() {
            o.ignore_case = !o.ignore_case;
        }
        if tool_button(ui, icons::ARROW_ELBOW_DOWN_LEFT, "忽略換行符號（CRLF / LF）", true, o.ignore_eol).clicked() {
            o.ignore_eol = !o.ignore_eol;
        }
        if tool_button(ui, icons::ROWS, "忽略空行", true, o.ignore_blank).clicked() {
            o.ignore_blank = !o.ignore_blank;
        }
        if o != self.cmp_opts {
            self.set_cmp_options(o);
        }
        ui.separator();
        let three = self.compare.as_ref().is_some_and(|c| c.pane_count() == 3);
        if !merging && tool_button(ui, icons::COLUMNS, "三欄比對（左｜中｜右，以中間為基準）", true, three).clicked() {
            self.cmp_set_three(!three);
        }
        let can_bin = self.compare.as_ref().is_some_and(|c| c.file_pair().is_some());
        if !merging && tool_button(ui, icons::BINARY, "二進位比對 (Ctrl+B)：左右兩欄都開啟檔案時可用", can_bin, false).clicked() {
            self.toggle_bin_compare();
        }
        if tool_button(ui, icons::LIST_NUMBERS, "行號", true, self.cmp_line_numbers).clicked() {
            self.cmp_line_numbers = !self.cmp_line_numbers;
        }
        if tool_button(ui, icons::MAGNIFYING_GLASS, "在目前的欄搜尋 (Ctrl+F)", true, false).clicked() {
            self.open_prompt(PromptKind::Find);
        }
        ui.separator();
        self.zoom_controls(ui);
        ui.separator();
        let close_tip = if merging { "結束合併（未儲存時會詢問）" } else { "關閉比對 (Esc)" };
        if tool_button(ui, icons::X, close_tip, true, false).clicked() {
            self.close_compare();
        }
    }

    /// Compare toolbar row 2: merge, difference navigation (merge mode: conflicts)
    fn compare_toolbar_nav(&mut self, ui: &mut egui::Ui) {
        use super::compare_view::Nav;
        let merge = [
            (icons::ARROW_FAT_RIGHT, "目前差異複製到右邊 (Alt+→)", true, false),
            (icons::ARROW_FAT_LEFT, "目前差異複製到左邊 (Alt+←)", false, false),
            (icons::ARROW_FAT_LINES_RIGHT, "全部複製到右邊的欄", true, true),
            (icons::ARROW_FAT_LINES_LEFT, "全部複製到左邊的欄", false, true),
        ];
        for (icon, tip, to_right, all) in merge {
            if tool_button(ui, icon, tip, true, false).clicked() {
                self.cmp_copy(to_right, all);
            }
        }
        ui.separator();
        let nav = [
            (icons::CARET_DOUBLE_UP, "第一個差異 (Alt+Home)", Nav::First),
            (icons::ARROW_UP, "上一個差異 (Alt+↑ / Shift+F7)", Nav::Prev),
            (icons::ARROW_DOWN, "下一個差異 (Alt+↓ / F7)", Nav::Next),
            (icons::CARET_DOUBLE_DOWN, "最後一個差異 (Alt+End)", Nav::Last),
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
        if ui.button("▲ 上一個衝突").on_hover_text("Shift+F8").clicked() {
            self.cmp_conflict(false);
        }
        if ui.button("▼ 下一個衝突").on_hover_text("F8").clicked() {
            self.cmp_conflict(true);
        }
        for (label, tip, pick) in [
            ("用左邊", "以左邊（theirs）的內容取代目前的衝突", Pick::Theirs),
            ("用右邊", "以右邊（mine）的內容取代目前的衝突", Pick::Mine),
            ("左＋右", "兩邊都要：左邊在前", Pick::TheirsMine),
            ("右＋左", "兩邊都要：右邊在前", Pick::MineTheirs),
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
        if ui.button(egui::RichText::new("完成並存檔").strong()).on_hover_text("寫出合併結果並結束").clicked() {
            self.merge_finish();
        }
    }

    /// Compare options as menu items
    pub(super) fn cmp_option_items(&mut self, ui: &mut egui::Ui) {
        use crate::compare::diff::Whitespace;
        let mut o = self.cmp_opts;
        ui.radio_value(&mut o.whitespace, Whitespace::Compare, "比對空白");
        ui.radio_value(&mut o.whitespace, Whitespace::Ends, "忽略行首、行尾的空白");
        ui.radio_value(&mut o.whitespace, Whitespace::All, "忽略所有空白");
        ui.checkbox(&mut o.ignore_case, "忽略大小寫");
        ui.checkbox(&mut o.ignore_eol, "忽略換行符號（CRLF / LF）");
        ui.checkbox(&mut o.ignore_blank, "忽略空行");
        ui.checkbox(&mut self.cmp_line_numbers, "行號");
        ui.checkbox(&mut self.cmp_syntax, "語法上色").on_hover_text("依副檔名為程式碼上色（差異仍以底色標示）");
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
            self.msg = "已重新載入".into();
        }
    }

    /// Binary compare toolbar: files, mode, search, navigation, zoom, close
    fn bin_toolbar(&mut self, ui: &mut egui::Ui) {
        use super::compare_view::Nav;
        if tool_button(ui, icons::GIT_DIFF, "比對多個檔案…（2 或 3 個）", true, false).clicked() {
            self.compare_dialog();
        }
        if tool_button(ui, icons::ARROWS_CLOCKWISE, "重新載入兩個檔案", true, false).clicked() {
            self.bin_reload();
        }
        if tool_button(ui, icons::BINARY, "二進位比對 (Ctrl+B)：再按一下改回文字比對", true, true).clicked() {
            self.toggle_bin_compare();
        }
        ui.separator();
        if tool_button(ui, icons::MAGNIFYING_GLASS, "在目前的欄搜尋 (Ctrl+F)", true, false).clicked() {
            self.open_prompt(PromptKind::Find);
        }
        if tool_button(ui, icons::LIST_NUMBERS, "跳至位移 (Ctrl+G)", true, false).clicked() {
            self.open_prompt(PromptKind::Goto);
        }
        ui.separator();
        let nav = [
            (icons::CARET_DOUBLE_UP, "第一個差異 (Alt+Home)", Nav::First),
            (icons::ARROW_UP, "上一個差異 (Alt+↑ / Shift+F7)", Nav::Prev),
            (icons::ARROW_DOWN, "下一個差異 (Alt+↓ / F7)", Nav::Next),
            (icons::CARET_DOUBLE_DOWN, "最後一個差異 (Alt+End)", Nav::Last),
        ];
        for (icon, tip, n) in nav {
            if tool_button(ui, icon, tip, true, false).clicked() {
                self.cmp_nav(n);
            }
        }
        ui.separator();
        self.zoom_controls(ui);
        ui.separator();
        if tool_button(ui, icons::X, "關閉比對 (Esc)", true, false).clicked() {
            self.close_compare();
        }
    }

    pub(super) fn bin_reload(&mut self) {
        if let Some(b) = &self.bin {
            let (paths, titles) = (b.paths(), b.titles());
            self.open_bin(&paths, &titles);
            if self.bin.is_some() {
                self.msg = "已重新載入".into();
            }
        }
    }

    pub(super) fn toolbar(&mut self, ui: &mut egui::Ui) {
        let has_doc = self.doc.is_some();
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
            if tool_button(ui, icons::FOLDER_OPEN, "開啟 (Ctrl+O)", true, false).clicked() {
                self.open_dialog();
            }
            if tool_button(ui, icons::FLOPPY_DISK, "儲存 (Ctrl+S)", has_doc, false).clicked() {
                self.save(false);
            }
            ui.separator();
            if tool_button(ui, icons::ARROW_COUNTER_CLOCKWISE, "復原 (Ctrl+Z)", has_doc, false).clicked() {
                self.undo(false);
            }
            if tool_button(ui, icons::ARROW_CLOCKWISE, "重做 (Ctrl+Y)", has_doc, false).clicked() {
                self.undo(true);
            }
            ui.separator();
            if tool_button(ui, icons::MAGNIFYING_GLASS, "搜尋 (Ctrl+F)", has_doc, false).clicked() {
                self.open_prompt(PromptKind::Find);
            }
            if tool_button(ui, icons::LIST_MAGNIFYING_GLASS, "搜尋全部 (Ctrl+Shift+F)", has_doc, false).clicked() {
                self.open_find_all();
            }
            if tool_button(ui, icons::LIST_NUMBERS, "跳至行 (Ctrl+G)", has_doc, false).clicked() {
                self.open_prompt(PromptKind::Goto);
            }
            ui.separator();
            if tool_button(ui, icons::BINARY, "二進位模式 (Ctrl+B)", true, self.hex_mode).clicked() {
                self.toggle_hex();
            }
            if tool_button(ui, icons::HIGHLIGHTER, "標亮搜尋字串", true, self.highlight).clicked() {
                self.highlight = !self.highlight;
            }
            ui.separator();
            if tool_button(ui, icons::GIT_DIFF, "比對模式：分別開啟左右兩個檔案", true, false).clicked() {
                self.enter_compare();
            }
            ui.separator();
            self.zoom_controls(ui);
        });
    }
}
