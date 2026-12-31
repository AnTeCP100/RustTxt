//! Menu, prompt bar, status bar

use crate::i18n::tr;
use crate::trf;
use super::*;
use super::widgets::close_button;

impl App {
    pub(super) fn menu(&mut self, ui: &mut egui::Ui) {
        let comparing = self.compare.is_some() || self.bin.is_some();
        let has_doc = !self.tabs.is_empty() && !comparing;
        // Search and goto also work on the focused compare pane
        let can_find = has_doc || comparing;
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button(tr("檔案"), |ui| {
                if ui.add_enabled(!comparing, egui::Button::new(tr("新增")).shortcut_text("Ctrl+N")).clicked() {
                    self.new_tab();
                }
                if ui.add_enabled(!comparing, egui::Button::new(tr("開啟…")).shortcut_text("Ctrl+O")).clicked() {
                    self.open_dialog();
                }
                if ui.add_enabled(has_doc, egui::Button::new(tr("關閉分頁")).shortcut_text("Ctrl+W")).clicked() {
                    self.request_close_tab(self.active);
                }
                ui.separator();
                if !comparing && ui.button(tr("比對模式")).on_hover_text(tr("開啟空白的比對畫面，再分別開啟左右兩個檔案")).clicked() {
                    self.enter_compare();
                }
                let n = self.compare.as_ref().map_or(self.cfg.cmp_panes as usize, |c| c.pane_count());
                let n = if self.merging() { 0 } else if self.bin.is_some() { 2 } else { n };
                for s in 0..n {
                    if ui.button(trf!("開啟{v1}的檔案…", v1 = compare_view::side_name(s, n))).clicked() {
                        self.cmp_open_side(s);
                    }
                }
                if ui.button(tr("比對多個檔案…")).on_hover_text(tr("一次選擇 2 或 3 個檔案，或按住 Ctrl 一次拖放 2 或 3 個檔案到視窗")).clicked() {
                    self.compare_dialog();
                }
                if comparing && ui.add(egui::Button::new(tr("關閉比對")).shortcut_text("Esc")).clicked() {
                    self.close_compare();
                }
                ui.separator();
                let save_label = if comparing { tr("儲存目前的欄") } else { tr("儲存") };
                if ui.add_enabled(can_find, egui::Button::new(save_label).shortcut_text("Ctrl+S")).clicked() {
                    if comparing { self.cmp_save(false) } else { self.save(false) }
                }
                if ui.add_enabled(can_find, egui::Button::new(tr("另存新檔…")).shortcut_text("Ctrl+Shift+S")).clicked() {
                    if comparing { self.cmp_save(true) } else { self.save(true) }
                }
                ui.checkbox(&mut self.keep_bak, tr("存檔時保留 .bak")).on_hover_text(
                    tr("儲存時把原本的檔案保留為「檔名.bak」（覆寫舊的 .bak）。\n只在本次執行有效，下次開啟時預設關閉。"),
                );
                ui.separator();
                if ui.button(tr("結束")).clicked() {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                }
            });
            ui.menu_button(tr("編輯"), |ui| {
                if ui.add_enabled(can_find, egui::Button::new(tr("復原")).shortcut_text("Ctrl+Z")).clicked() {
                    self.undo(false);
                }
                if ui.add_enabled(can_find, egui::Button::new(tr("重做")).shortcut_text("Ctrl+Y")).clicked() {
                    self.undo(true);
                }
                ui.separator();
                if ui.add_enabled(can_find, egui::Button::new(tr("剪下")).shortcut_text("Ctrl+X")).clicked() {
                    self.copy(ui.ctx(), true);
                }
                if ui.add_enabled(can_find, egui::Button::new(tr("複製")).shortcut_text("Ctrl+C")).clicked() {
                    self.copy(ui.ctx(), false);
                }
                if ui.add_enabled(can_find, egui::Button::new(tr("全選")).shortcut_text("Ctrl+A")).clicked() {
                    if let Some((d, _)) = self.target() {
                        d.select_all();
                    }
                }
                ui.separator();
                if ui.add_enabled(can_find, egui::Button::new(tr("搜尋…")).shortcut_text("Ctrl+F")).clicked() {
                    self.open_prompt(PromptKind::Find);
                }
                let editor = !comparing && self.cur().is_some_and(|t| matches!(t.body, Body::Edit(_)));
                if ui
                    .add_enabled(editor, egui::Button::new(tr("取代…")).shortcut_text("Ctrl+H"))
                    .on_disabled_hover_text(tr("只有編輯器模式可以取代"))
                    .clicked()
                {
                    self.open_replace();
                }
                if ui.add_enabled(can_find, egui::Button::new(tr("找下一個")).shortcut_text("F3")).clicked() {
                    self.find_dir(false);
                }
                if ui.add_enabled(can_find, egui::Button::new(tr("找上一個")).shortcut_text("Shift+F3")).clicked() {
                    self.find_dir(true);
                }
                let big = has_doc;
                if ui
                    .add_enabled(big, egui::Button::new(tr("搜尋全部…")).shortcut_text("Ctrl+Shift+F"))
                    .clicked()
                {
                    self.open_find_all();
                }
                if ui.add_enabled(can_find, egui::Button::new(tr("跳至行…")).shortcut_text("Ctrl+G")).clicked() {
                    self.open_prompt(PromptKind::Goto);
                }
            });
            ui.menu_button(tr("檢視"), |ui| {
                if ui.add(egui::Button::new(tr("放大字型")).shortcut_text("Ctrl++")).clicked() {
                    self.zoom(1.0);
                }
                if ui.add(egui::Button::new(tr("縮小字型")).shortcut_text("Ctrl+-")).clicked() {
                    self.zoom(-1.0);
                }
                ui.separator();
                ui.checkbox(&mut self.show_toolbar, tr("工具列"));
                ui.checkbox(&mut self.highlight, tr("標亮搜尋字串"));
                let mut hex_on = self.hex_mode();
                if ui.add_enabled(has_doc, egui::Checkbox::new(&mut hex_on, format!("{}  Ctrl+B", tr("二進位模式")))).clicked() {
                    self.toggle_hex();
                }
                ui.separator();
                ui.menu_button(tr("分頁位置"), |ui| {
                    for (pos, label) in TabPos::ALL {
                        ui.radio_value(&mut self.tab_pos, pos, tr(label));
                    }
                });
                if ui.add_enabled(self.tabs.len() > 1, egui::Button::new(tr("下一個分頁")).shortcut_text("Ctrl+Tab")).clicked() {
                    self.cycle_tab(1);
                }
                if ui.add_enabled(self.tabs.len() > 1, egui::Button::new(tr("上一個分頁")).shortcut_text("Ctrl+Shift+Tab")).clicked() {
                    self.cycle_tab(-1);
                }
            });
            if comparing {
                use super::compare_view::Nav;
                ui.menu_button(tr("比對"), |ui| {
                    if self.bin.is_some() {
                        for (label, key, n) in [
                            (tr("第一個差異"), "Alt+Home", Nav::First),
                            (tr("上一個差異"), "Alt+↑ / Shift+F7", Nav::Prev),
                            (tr("下一個差異"), "Alt+↓ / F7", Nav::Next),
                            (tr("最後一個差異"), "Alt+End", Nav::Last),
                        ] {
                            if ui.add(egui::Button::new(label).shortcut_text(key)).clicked() {
                                self.cmp_nav(n);
                            }
                        }
                        ui.separator();
                        let mut on = true;
                        if ui.checkbox(&mut on, format!("{}  Ctrl+B", tr("二進位比對"))).clicked() {
                            self.toggle_bin_compare();
                        }
                        if ui.button(tr("重新載入")).clicked() {
                            self.bin_reload();
                        }
                        return;
                    }
                    if self.merging() {
                        use super::compare_view::Pick;
                        if ui.add(egui::Button::new(tr("上一個衝突")).shortcut_text("Shift+F8")).clicked() {
                            self.cmp_conflict(false);
                        }
                        if ui.add(egui::Button::new(tr("下一個衝突")).shortcut_text("F8")).clicked() {
                            self.cmp_conflict(true);
                        }
                        for (label, pick) in [
                            (tr("衝突用左邊"), Pick::Theirs),
                            (tr("衝突用右邊"), Pick::Mine),
                            (tr("衝突用左邊＋右邊"), Pick::TheirsMine),
                            (tr("衝突用右邊＋左邊"), Pick::MineTheirs),
                        ] {
                            if ui.button(label).clicked() {
                                self.cmp_resolve(pick);
                            }
                        }
                        if ui.button(tr("完成並存檔")).clicked() {
                            self.merge_finish();
                        }
                        ui.separator();
                    }
                    for (label, key, n) in [
                        (tr("第一個差異"), "Alt+Home", Nav::First),
                        (tr("上一個差異"), "Alt+↑ / Shift+F7", Nav::Prev),
                        (tr("下一個差異"), "Alt+↓ / F7", Nav::Next),
                        (tr("最後一個差異"), "Alt+End", Nav::Last),
                    ] {
                        if ui.add(egui::Button::new(label).shortcut_text(key)).clicked() {
                            self.cmp_nav(n);
                        }
                    }
                    ui.separator();
                    for (label, key, from, all) in [
                        (tr("目前差異複製到右邊"), "Alt+→", true, false),
                        (tr("目前差異複製到左邊"), "Alt+←", false, false),
                        (tr("全部複製到右邊"), "", true, true),
                        (tr("全部複製到左邊"), "", false, true),
                    ] {
                        if ui.add(egui::Button::new(label).shortcut_text(key)).clicked() {
                            self.cmp_copy(from, all);
                        }
                    }
                    ui.separator();
                    let mut three = self.compare.as_ref().is_some_and(|c| c.pane_count() == 3);
                    if ui.checkbox(&mut three, tr("三欄")).clicked() {
                        self.cmp_set_three(three);
                    }
                    let can_bin = self.compare.as_ref().is_some_and(|c| c.file_pair().is_some());
                    let mut bin = false;
                    if ui
                        .add_enabled(can_bin, egui::Checkbox::new(&mut bin, format!("{}  Ctrl+B", tr("二進位比對"))))
                        .on_hover_text(tr("以十六進位逐 byte 比對左右兩個檔案"))
                        .on_disabled_hover_text(tr("左右兩欄都開啟檔案（非三欄、非合併）才能使用"))
                        .clicked()
                    {
                        self.toggle_bin_compare();
                    }
                    if ui.button(tr("欄寬平均分配")).on_hover_text(tr("也可拖曳欄標題之間的把手調整，按兩下恢復平均")).clicked() {
                        if let Some(c) = self.compare.as_mut() {
                            c.set_widths(&[]);
                        }
                    }
                    self.cmp_option_items(ui);
                    ui.separator();
                    if ui.button(tr("左右互換")).clicked() {
                        self.cmp_swap();
                    }
                    if ui.button(tr("重新載入")).clicked() {
                        self.cmp_reload();
                    }
                });
            }
            if ui.button(tr("設定")).clicked() {
                self.settings_dlg = Some(SettingsDlg {
                    shell: crate::shell::is_registered(),
                    single: self.cfg.single_instance,
                    lang: self.cfg.lang.clone(),
                    editor_mb: self.cfg.editor_max_mb,
                    restore_tabs: self.cfg.restore_tabs,
                    restore_unsaved: self.cfg.restore_unsaved,
                });
            }
            if ui.button(tr("關於")).clicked() {
                self.about_open = true;
            }
        });
    }

    pub(super) fn prompt_bar(&mut self, ui: &mut egui::Ui) {
        let Some(kind) = self.prompt else { return };
        let comparing_bar = self.compare.is_some();
        let replace_row = kind == PromptKind::Find
            && self.replace_open
            && !comparing_bar
            && self.bin.is_none()
            && self.cur().is_some_and(|t| matches!(t.body, Body::Edit(_)));
        ui.horizontal(|ui| {
            ui.label(match (kind, (self.hex_mode() && !comparing_bar) || self.bin.is_some()) {
                (PromptKind::Find, _) => tr("搜尋:"),
                (PromptKind::Goto, false) => tr("跳至行號 (或 50%):"),
                (PromptKind::Goto, true) => tr("跳至位移 (十進位、0x1A2B 或 50%):"),
            });
            let mut out = egui::TextEdit::singleline(&mut self.prompt_text).desired_width(320.0).show(ui);
            let r = out.response.clone();
            if std::mem::take(&mut self.focus_prompt) {
                r.request_focus();
            }
            // Ctrl+F / Ctrl+G: select the whole text so typing replaces it
            if std::mem::take(&mut self.select_prompt) {
                use egui::text::{CCursor, CCursorRange};
                let n = self.prompt_text.chars().count();
                out.state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(n))));
                out.state.store(ui.ctx(), r.id);
            }
            let (enter, shift) = ui.input(|i| (i.key_pressed(Key::Enter), i.modifiers.shift));
            let enter = r.lost_focus() && enter;
            if enter {
                super::widgets::consume_enter(ui);
            }
            let mut go = false;
            if kind == PromptKind::Find {
                let comparing = self.compare.is_some();
                if let Some((d, _)) = self.target() {
                    if !comparing {
                        ui.checkbox(d.search_hex_mut(), tr("十六進位")).on_hover_text(tr("以位元組搜尋，例如 FF D8 FF"));
                    }
                    let hex = d.search_hex();
                    ui.add_enabled(!hex, egui::Checkbox::new(d.match_case_mut(), tr("大小寫需一致")))
                        .on_hover_text(tr("不勾選時英文字母不分大小寫"))
                        .on_disabled_hover_text(tr("十六進位搜尋一律完全相同"));
                    if let Some(x) = d.extended_mut() {
                        ui.add_enabled(!hex, egui::Checkbox::new(x, tr("延伸模式")))
                            .on_hover_text(trf!("搜尋和取代的 {codes} 代表換行、歸位、Tab、反斜線", codes = r"\n \r \t \\"));
                    }
                }
                // Direction toggle: Enter searches in the current direction, Shift+Enter reverses
                if ui.selectable_label(self.search_up, tr("▲ 向上")).on_hover_text(tr("向上搜尋")).clicked() {
                    self.search_up = true;
                }
                if ui.selectable_label(!self.search_up, tr("▼ 向下")).on_hover_text(tr("向下搜尋")).clicked() {
                    self.search_up = false;
                }
                ui.separator();
                if ui.button(tr("上一個")).on_hover_text("Shift+F3").clicked() {
                    self.search_up = true;
                    go = true;
                }
                if ui.button(tr("下一個")).on_hover_text("F3").clicked() {
                    self.search_up = false;
                    go = true;
                }
            } else {
                go = ui.button(tr("跳至")).clicked();
            }
            if close_button(ui).on_hover_text(tr("關閉 (Esc)")).clicked() {
                self.prompt = None;
                self.focus_editor();
            } else if enter && kind == PromptKind::Find && shift {
                // Shift+Enter: search once in the opposite direction without changing the selected direction
                let saved = self.search_up;
                self.search_up = !saved;
                self.run_prompt();
                self.search_up = saved;
            } else if enter || go {
                self.run_prompt();
            }
        });
        if !replace_row || self.prompt.is_none() {
            return;
        }
        let hex = self.cur().is_some_and(|t| matches!(&t.body, Body::Edit(d) if d.search_hex));
        let mut act = None;
        ui.horizontal(|ui| {
            ui.label(tr("取代為:"));
            let r = egui::TextEdit::singleline(&mut self.replace_text).desired_width(320.0).show(ui).response;
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if enter {
                super::widgets::consume_enter(ui);
                r.request_focus();
            }
            let tip = tr("十六進位搜尋不支援取代");
            if ui.add_enabled(!hex, egui::Button::new(tr("取代"))).on_hover_text(tr("取代選取的符合字串，再找下一個")).on_disabled_hover_text(tip).clicked() || (enter && !hex) {
                act = Some(false);
            }
            if ui.add_enabled(!hex, egui::Button::new(tr("全部取代"))).on_hover_text(tr("取代整份文件，可一次復原")).on_disabled_hover_text(tip).clicked() {
                act = Some(true);
            }
        });
        if let Some(all) = act {
            self.do_replace(all);
        }
    }

    pub(super) fn status_bar(&mut self, ui: &mut egui::Ui) {
        let mut switch = false;
        ui.horizontal(|ui| {
            if let Some(b) = &self.bin {
                ui.label(b.status());
                if !self.msg.is_empty() {
                    ui.separator();
                    ui.label(&self.msg);
                }
                return;
            }
            if let Some(c) = &self.compare {
                ui.label(c.status());
                if let Some(name) = c.syntax_name().filter(|_| self.cmp_syntax) {
                    ui.separator();
                    ui.label(name);
                }
                if !self.msg.is_empty() {
                    ui.separator();
                    ui.label(&self.msg);
                }
                return;
            }
            let Some(t) = self.tabs.get(self.active) else {
                ui.label(&self.msg);
                return;
            };
            match &t.body {
                Body::Parked(..) => {}
                Body::Loading(l) => {
                    ui.spinner();
                    ui.label(trf!("載入中… {name}", name = l.name));
                }
                Body::Big(d) => {
                    if let Some(j) = &t.saving {
                        let text = if j.cancelled() {
                            tr("取消中…").to_string()
                        } else if j.syncing() {
                            tr("寫入磁碟中…").to_string()
                        } else {
                            trf!("儲存中 {v1}%", v1 = format!("{:.0}", j.progress() * 100.0))
                        };
                        ui.add(egui::ProgressBar::new(j.progress()).desired_width(160.0).text(text));
                        if !j.syncing() && !j.cancelled() && ui.button(tr("取消儲存")).clicked() {
                            j.cancel();
                        }
                        ui.separator();
                    }
                    if mode_badge(ui, false, t.untitled || t.saving.is_some()) {
                        switch = true;
                    }
                    ui.separator();
                    if t.hex_mode {
                        ui.label(t.hex.status(d));
                    } else {
                        status_pos(ui, d);
                    }
                    if let Some((s, e)) = d.selection() {
                        ui.separator();
                        ui.label(trf!("已選取 {v1}", v1 = human(e - s)));
                    }
                    ui.separator();
                    ui.label(human(d.buf.len()));
                    ui.separator();
                    if t.hex_mode {
                        ui.label(tr("二進位"));
                    } else {
                        ui.label(if d.newline == b"\r\n" { "CRLF" } else { "LF" });
                        ui.separator();
                        ui.label("UTF-8");
                    }
                    if let Some(p) = d.buf.index_progress() {
                        ui.separator();
                        ui.add(egui::ProgressBar::new(p as f32).desired_width(120.0).text(trf!("建立行索引 {v1}%", v1 = format!("{:.0}", p * 100.0))));
                    }
                }
                Body::Edit(d) => {
                    if mode_badge(ui, true, t.untitled) {
                        switch = true;
                    }
                    ui.separator();
                    status_pos(ui, d);
                    if let Some((s, e)) = d.selection() {
                        ui.separator();
                        ui.label(trf!("已選取 {v1}", v1 = human(e - s)));
                    }
                    ui.separator();
                    ui.label(human(d.len()));
                    ui.separator();
                    ui.label(d.eol_name());
                    ui.separator();
                    ui.label(d.enc.name());
                    if let super::ed_syntax::TabSyntax::On(s) = &t.syn {
                        ui.separator();
                        ui.label(s.lang());
                    }
                }
            }
            if !self.msg.is_empty() {
                ui.separator();
                ui.label(&self.msg);
            }        });
        if switch {
            let i = self.active;
            let big = self.tabs[i].is_editor();
            self.switch_engine(i, big, false);
        }
    }
}

/// Engine badge in the status bar; true when clicked (reopen with the other engine)
fn mode_badge(ui: &mut egui::Ui, editor: bool, locked: bool) -> bool {
    let (label, tip) = if editor {
        (tr("編輯器"), tr("編輯器模式：整份文字載入記憶體，CR / LF / CRLF 都算換行，依原本的編碼存檔。\n按一下改用大檔模式重新開啟"))
    } else {
        (tr("大檔模式"), tr("大檔模式：直接對應檔案，任何大小都能立即開啟。\n行號只計算 LF，單獨的 CR 不算換行（與 Notepad++ 可能不同）。\n按一下改用編輯器模式重新開啟"))
    };
    ui.add_enabled(!locked, egui::Button::new(label).small()).on_hover_text(tip).clicked()
}

/// "Line x / y   Column z" of the cursor
fn status_pos(ui: &mut egui::Ui, d: &dyn TextDoc) {
    let line = d.line_of(d.cursor()).map_or("?".into(), |l| (l + 1).to_string());
    let total = d.line_count().map_or("?".into(), |n| n.to_string());
    let cls = d.line_start(d.cursor());
    ui.label(trf!("行 {line} / {total}   欄 {v3}", line = line, total = total, v3 = d.col_of(cls, d.cursor()) + 1));
}