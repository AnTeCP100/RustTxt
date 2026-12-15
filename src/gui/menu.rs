//! Menu, prompt bar, status bar

use super::*;
use super::widgets::close_button;

impl App {
    pub(super) fn menu(&mut self, ui: &mut egui::Ui) {
        let comparing = self.compare.is_some() || self.bin.is_some();
        let has_doc = self.doc.is_some() && !comparing;
        // Search and goto also work on the focused compare pane
        let can_find = has_doc || comparing;
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("檔案", |ui| {
                if ui.add_enabled(!comparing, egui::Button::new("開啟…        Ctrl+O")).clicked() {
                    self.open_dialog();
                }
                ui.separator();
                if !comparing && ui.button("比對模式").on_hover_text("開啟空白的比對畫面，再分別開啟左右兩個檔案").clicked() {
                    self.enter_compare();
                }
                let n = self.compare.as_ref().map_or(self.cfg.cmp_panes as usize, |c| c.pane_count());
                let n = if self.merging() { 0 } else if self.bin.is_some() { 2 } else { n };
                for s in 0..n {
                    if ui.button(format!("開啟{}的檔案…", compare_view::side_name(s, n))).clicked() {
                        self.cmp_open_side(s);
                    }
                }
                if ui.button("比對多個檔案…").on_hover_text("一次選擇 2 或 3 個檔案，或一次拖放 2 或 3 個檔案到視窗").clicked() {
                    self.compare_dialog();
                }
                if comparing && ui.button("關閉比對    Esc").clicked() {
                    self.close_compare();
                }
                ui.separator();
                let save_label = if comparing { "儲存目前的欄  Ctrl+S" } else { "儲存          Ctrl+S" };
                if ui.add_enabled(can_find, egui::Button::new(save_label)).clicked() {
                    if comparing { self.cmp_save(false) } else { self.save(false) }
                }
                if ui.add_enabled(can_find, egui::Button::new("另存新檔…  Ctrl+Shift+S")).clicked() {
                    if comparing { self.cmp_save(true) } else { self.save(true) }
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
                if ui.add_enabled(can_find, egui::Button::new("復原      Ctrl+Z")).clicked() {
                    self.undo(false);
                }
                if ui.add_enabled(can_find, egui::Button::new("重做      Ctrl+Y")).clicked() {
                    self.undo(true);
                }
                ui.separator();
                if ui.add_enabled(can_find, egui::Button::new("剪下      Ctrl+X")).clicked() {
                    self.copy(ui.ctx(), true);
                }
                if ui.add_enabled(can_find, egui::Button::new("複製      Ctrl+C")).clicked() {
                    self.copy(ui.ctx(), false);
                }
                if ui.add_enabled(can_find, egui::Button::new("全選      Ctrl+A")).clicked() {
                    if let Some((d, _)) = self.target() {
                        d.select_all();
                    }
                }
                ui.separator();
                if ui.add_enabled(can_find, egui::Button::new("搜尋…    Ctrl+F")).clicked() {
                    self.open_prompt(PromptKind::Find);
                }
                if ui.add_enabled(can_find, egui::Button::new("找下一個  F3")).clicked() {
                    self.find_dir(false);
                }
                if ui.add_enabled(can_find, egui::Button::new("找上一個  Shift+F3")).clicked() {
                    self.find_dir(true);
                }
                if ui.add_enabled(has_doc, egui::Button::new("搜尋全部…  Ctrl+Shift+F")).clicked() {
                    self.open_find_all();
                }
                if ui.add_enabled(can_find, egui::Button::new("跳至行…  Ctrl+G")).clicked() {
                    self.open_prompt(PromptKind::Goto);
                }
            });
            ui.menu_button("檢視", |ui| {
                if ui.button("放大字型  Ctrl++").clicked() {
                    self.zoom(1.0);
                }
                if ui.button("縮小字型  Ctrl+-").clicked() {
                    self.zoom(-1.0);
                }
                ui.separator();
                ui.checkbox(&mut self.show_toolbar, "工具列");
                ui.checkbox(&mut self.highlight, "標亮搜尋字串");
                let mut hex_on = self.hex_mode;
                if ui.add_enabled(!comparing, egui::Checkbox::new(&mut hex_on, "二進位模式  Ctrl+B")).clicked() {
                    self.toggle_hex();
                }
            });
            if comparing {
                use super::compare_view::Nav;
                ui.menu_button("比對", |ui| {
                    if self.bin.is_some() {
                        for (label, n) in [
                            ("第一個差異      Alt+Home", Nav::First),
                            ("上一個差異      Alt+↑ / Shift+F7", Nav::Prev),
                            ("下一個差異      Alt+↓ / F7", Nav::Next),
                            ("最後一個差異    Alt+End", Nav::Last),
                        ] {
                            if ui.button(label).clicked() {
                                self.cmp_nav(n);
                            }
                        }
                        ui.separator();
                        let mut on = true;
                        if ui.checkbox(&mut on, "二進位比對  Ctrl+B").clicked() {
                            self.toggle_bin_compare();
                        }
                        if ui.button("重新載入").clicked() {
                            self.bin_reload();
                        }
                        return;
                    }
                    if self.merging() {
                        use super::compare_view::Pick;
                        if ui.button("上一個衝突      Shift+F8").clicked() {
                            self.cmp_conflict(false);
                        }
                        if ui.button("下一個衝突      F8").clicked() {
                            self.cmp_conflict(true);
                        }
                        for (label, pick) in [
                            ("衝突用左邊", Pick::Theirs),
                            ("衝突用右邊", Pick::Mine),
                            ("衝突用左邊＋右邊", Pick::TheirsMine),
                            ("衝突用右邊＋左邊", Pick::MineTheirs),
                        ] {
                            if ui.button(label).clicked() {
                                self.cmp_resolve(pick);
                            }
                        }
                        if ui.button("完成並存檔").clicked() {
                            self.merge_finish();
                        }
                        ui.separator();
                    }
                    for (label, n) in [
                        ("第一個差異      Alt+Home", Nav::First),
                        ("上一個差異      Alt+↑ / Shift+F7", Nav::Prev),
                        ("下一個差異      Alt+↓ / F7", Nav::Next),
                        ("最後一個差異    Alt+End", Nav::Last),
                    ] {
                        if ui.button(label).clicked() {
                            self.cmp_nav(n);
                        }
                    }
                    ui.separator();
                    for (label, from, all) in [
                        ("目前差異複製到右邊  Alt+→", true, false),
                        ("目前差異複製到左邊  Alt+←", false, false),
                        ("全部複製到右邊", true, true),
                        ("全部複製到左邊", false, true),
                    ] {
                        if ui.button(label).clicked() {
                            self.cmp_copy(from, all);
                        }
                    }
                    ui.separator();
                    let mut three = self.compare.as_ref().is_some_and(|c| c.pane_count() == 3);
                    if ui.checkbox(&mut three, "三欄").clicked() {
                        self.cmp_set_three(three);
                    }
                    let can_bin = self.compare.as_ref().is_some_and(|c| c.file_pair().is_some());
                    let mut bin = false;
                    if ui
                        .add_enabled(can_bin, egui::Checkbox::new(&mut bin, "二進位比對  Ctrl+B"))
                        .on_hover_text("以十六進位逐 byte 比對左右兩個檔案")
                        .on_disabled_hover_text("左右兩欄都開啟檔案（非三欄、非合併）才能使用")
                        .clicked()
                    {
                        self.toggle_bin_compare();
                    }
                    if ui.button("欄寬平均分配").on_hover_text("也可拖曳欄標題之間的把手調整，按兩下恢復平均").clicked() {
                        if let Some(c) = self.compare.as_mut() {
                            c.set_widths(&[]);
                        }
                    }
                    self.cmp_option_items(ui);
                    ui.separator();
                    if ui.button("左右互換").clicked() {
                        self.cmp_swap();
                    }
                    if ui.button("重新載入").clicked() {
                        self.cmp_reload();
                    }
                });
            }
            if ui.button("設定").clicked() {
                self.settings_dlg = Some(crate::shell::is_registered());
            }
            if ui.button("關於").clicked() {
                self.about_open = true;
            }
        });
    }

    pub(super) fn prompt_bar(&mut self, ui: &mut egui::Ui) {
        let Some(kind) = self.prompt else { return };
        let comparing_bar = self.compare.is_some();
        ui.horizontal(|ui| {
            ui.label(match (kind, (self.hex_mode && !comparing_bar) || self.bin.is_some()) {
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
                let comparing = self.compare.is_some();
                if let Some((d, _)) = self.target() {
                    if !comparing {
                        ui.checkbox(&mut d.search_hex, "十六進位").on_hover_text("以位元組搜尋，例如 FF D8 FF");
                    }
                    let hex = d.search_hex;
                    ui.add_enabled(!hex, egui::Checkbox::new(&mut d.match_case, "大小寫需一致"))
                        .on_hover_text("不勾選時英文字母不分大小寫")
                        .on_disabled_hover_text("十六進位搜尋一律完全相同");
                }
                // Direction toggle: Enter searches in the current direction, Shift+Enter reverses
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
                self.view.focus = true;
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
    }

    pub(super) fn status_bar(&mut self, ui: &mut egui::Ui) {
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
}
