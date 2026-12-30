//! Dialogs: discard-changes confirmation, background save completion, about

use crate::i18n::tr;
use crate::trf;
use super::*;

impl App {
    pub(super) fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(Pending::CloseTab(id)) = self.pending else { return };
        let Some(i) = self.tab_index(id) else {
            self.pending = None;
            return;
        };
        let mut choice = None; // Some(true) = save, Some(false) = don't save
        let mut cancel = false;
        let name = self.tabs[i].name().to_string();
        let frame = widgets::dialog_frame(&ctx.global_style());
        let resp = egui::Modal::new(egui::Id::unique("confirm")).frame(frame).show(ctx, |ui| {
            ui.set_width(380.0);
            let warn = ui.visuals().warn_fg_color;
            widgets::dialog_header(ui, icons::WARNING_CIRCLE, warn, tr("尚未儲存"), &trf!("「{name}」有未儲存的修改，要先儲存嗎？", name = name));
            widgets::dialog_buttons(ui, |ui| {
                if widgets::dialog_button(ui, tr("取消"), false).clicked() {
                    cancel = true;
                }
                if widgets::dialog_button(ui, tr("不儲存"), false).clicked() {
                    choice = Some(false);
                }
                if widgets::dialog_button(ui, tr("儲存"), true).clicked() {
                    choice = Some(true);
                }
            });
        });
        if cancel || resp.should_close() {
            self.pending = None;
            return;
        }
        let Some(save) = choice else { return };
        self.pending = None;
        if save {
            self.activate(i);
            self.save(false);
            // Background save: close only after success; nothing if it never started (dialog cancelled, disk full)
            if let Some(t) = self.tabs.get_mut(i).filter(|t| t.saving.is_some()) {
                t.close_after_save = true;
            } else if self.tabs.get(i).is_some_and(|t| t.is_editor() && !t.is_dirty()) {
                // Editor engine saved on this thread
                self.remove_tab(i);
            }
            return;
        }
        self.remove_tab(i);
    }

    /// Finish background saves of all tabs
    pub(super) fn poll_save(&mut self, ctx: &egui::Context) {
        let mut i = 0;
        while i < self.tabs.len() {
            if !self.poll_save_tab(i, ctx) {
                i += 1;
            }
        }
    }

    /// When tab i's background save finishes writing, replace the original on the main thread.
    /// Returns true if the tab was closed (close_after_save)
    fn poll_save_tab(&mut self, i: usize, ctx: &egui::Context) -> bool {
        let t = &mut self.tabs[i];
        let Some(job) = t.saving.as_mut() else { return false };
        let Some(r) = job.poll() else {
            ctx.request_repaint_after(Duration::from_millis(50));
            return false;
        };
        let started = job.started();
        t.saving = None;
        // Find-all started during the save holds the old file's mmap; stop it before replacing
        let stopped = t.find_all.stop();
        let Body::Big(d) = &mut t.body else { return false };
        // Use the keep-.bak setting from when the save started
        let keep_bak = t.save_keep_bak;
        let r = r.map(|mut w| {
            w.keep_bak = keep_bak;
            w
        });
        let mut res = d.finish_save(r, started, false);
        // Possibly only the attributes could not be kept: ask, then retry without attributes (tmp file already written)
        if let Err(crate::core::doc::SaveFail { msg, retry: Some(w) }) = res {
            let go = rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Warning)
                .set_title("BigEdit")
                .set_description(trf!(
                    "無法取代原檔：{msg}\n\n可能是無法保留原檔的屬性（權限、擁有者等設定）。\n仍要儲存嗎？新檔案會改用資料夾的預設權限。",
                    msg = msg.trim_start_matches(tr("儲存失敗: "))
                ))
                .show();
            res = if go == rfd::MessageDialogResult::Yes {
                d.finish_save(Ok(w), started, true)
            } else {
                w.discard();
                Err(crate::core::doc::SaveFail { msg: tr("已取消儲存，檔案未變更").into(), retry: None })
            };
        }
        match res.map_err(|f| f.msg) {
            Ok(m) => {
                t.saved_ok();
                self.msg = m;
                if t.save_stopped_search || stopped {
                    self.msg.push_str(tr("（已停止進行中的搜尋全部）"));
                }
                if t.close_after_save {
                    self.remove_tab(i);
                    return true;
                }
                if let Some(hex) = t.switch_after_save.take() {
                    let big = t.is_editor();
                    self.reopen(i, big, hex);
                }
            }
            Err(e) => {
                self.msg = e;
                t.switch_after_save = None;
                if std::mem::take(&mut t.close_after_save) {
                    self.msg.push_str(tr("。未儲存成功，分頁未關閉"));
                }
            }
        }
        false
    }

    pub(super) fn settings_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dlg) = self.settings_dlg.clone() else { return };
        let SettingsDlg { shell: shell_on, single, lang, editor_mb, restore_tabs, restore_unsaved } = &mut dlg;
        let (mut save, mut cancel) = (false, false);
        let resp = egui::Modal::new(egui::Id::unique("settings")).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.heading(tr("設定"));
            ui.add_space(6.0);
            settings_section(ui, tr("一般"), |ui| {
                ui.label(tr("介面語言"));
                let name = |code: &str| match crate::i18n::Lang::from_code(code) {
                    Some(l) => crate::i18n::Lang::ALL.iter().find(|(x, _)| *x == l).map_or("", |(_, n)| *n),
                    None => tr("自動（依 Windows 語言）"),
                };
                egui::ComboBox::from_id_salt("lang").width(220.0).selected_text(name(lang)).show_ui(ui, |ui| {
                    ui.selectable_value(lang, "auto".to_string(), tr("自動（依 Windows 語言）"));
                    for (l, n) in crate::i18n::Lang::ALL {
                        ui.selectable_value(lang, l.code().to_string(), n);
                    }
                });
                ui.end_row();
                ui.label(tr("開檔方式"));
                ui.checkbox(single, tr("使用已開啟的視窗")).on_hover_text(tr("從檔案總管或其他程式開檔時，加到目前視窗的新分頁。比對與合併（SVN）一律另開視窗。"));
                ui.end_row();
                ui.label(tr("啟動時"));
                ui.checkbox(restore_tabs, tr("還原上次開啟的分頁")).on_hover_text(tr("記住分頁的順序、游標與捲動位置。大檔模式的分頁點到才會開啟。同時開多個視窗時，只有第一個視窗會記住。"));
                ui.end_row();
                ui.label("");
                ui.add_enabled(*restore_tabs, egui::Checkbox::new(restore_unsaved, tr("連同未儲存的修改和新文件")))
                    .on_hover_text(tr("編輯器模式的未儲存修改和新文件，停止打字幾秒後備份，關閉視窗時不再詢問，下次開啟時還原。大檔模式的修改不會備份，關閉視窗時仍會詢問。"));
                ui.end_row();
            });
            settings_section(ui, tr("開檔"), |ui| {
                ui.label(tr("編輯器模式上限"));
                ui.add(egui::DragValue::new(editor_mb).range(1..=crate::settings::MAX_EDITOR_MB).suffix(" MB")).on_hover_text(tr("小於這個大小用編輯器模式（CR / LF / CRLF 都算換行）；更大的檔案和二進位檔用大檔模式，任何大小都能立即開啟。只影響之後開啟的檔案。"));
                ui.end_row();
            });
            settings_section(ui, tr("檔案總管"), |ui| {
                ui.label(tr("右鍵選單"));
                ui.checkbox(shell_on, tr("加入檔案總管右鍵選單")).on_hover_text(tr("Open with BigEdit、Queue for Comparison、Compare File、Clear Comparison Queue。只影響目前的使用者。"));
                ui.end_row();
                ui.label(tr("比對佇列"));
                ui.vertical(|ui| {
                    let q = crate::shell::queue();
                    if q.is_empty() {
                        ui.label(egui::RichText::new(tr("（空的）")).weak());
                    }
                    for p in &q {
                        ui.label(egui::RichText::new(p.display().to_string()).monospace());
                    }
                    if ui.add_enabled(!q.is_empty(), egui::Button::new(tr("清除佇列"))).clicked() {
                        if let Err(e) = crate::shell::clear_queue() {
                            self.msg = trf!("無法清除比對佇列：{e}", e = e);
                        }
                    }
                });
                ui.end_row();
            });
            ui.add_space(4.0);
            ui.separator();
            ui.horizontal(|ui| {
                if let Some(p) = crate::settings::path() {
                    ui.label(egui::RichText::new(trf!("設定檔：{v1}", v1 = p.display())).weak().small()).on_hover_text(p.display().to_string());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // Right to left: Cancel ends up rightmost
                    cancel = ui.button(format!("  {}  ", tr("取消"))).clicked();
                    save = ui.button(format!("  {}  ", tr("儲存"))).clicked();
                });
            });
        });
        if save {
            // Language applies at once: every label is looked up each frame
            crate::i18n::set(crate::i18n::resolve(&dlg.lang));
            self.cfg.lang = dlg.lang.clone();
            self.cfg.editor_max_mb = dlg.editor_mb;
            // Read by each new process at start-up, so it applies to the next file opened
            self.cfg.single_instance = dlg.single;
            self.cfg.restore_tabs = dlg.restore_tabs;
            self.cfg.restore_unsaved = dlg.restore_unsaved;
            if dlg.shell != crate::shell::is_registered() {
                let (res, done) = if dlg.shell {
                    (crate::shell::register(), tr("已加入右鍵選單"))
                } else {
                    (crate::shell::unregister(), tr("已移除右鍵選單"))
                };
                self.msg = match res {
                    Ok(()) => trf!("{done}，立即生效", done = done),
                    Err(e) => trf!("無法更新右鍵選單：{e}", e = e),
                };
            }
        }
        self.settings_dlg = Some(dlg);
        if save || cancel || resp.should_close() {
            self.settings_dlg = None;
            self.focus_editor();
        }
    }

    pub(super) fn about_dialog(&mut self, ctx: &egui::Context) {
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
                ui.label(trf!("版本 {VERSION}", VERSION = VERSION));
                ui.add_space(8.0);
                ui.label(tr("大檔案文字 / 二進位編輯器"));
                ui.add_space(8.0);
                ui.label(egui::RichText::new(tr("使用 Rust 與 egui 製作")).weak());
                ui.add_space(8.0);
                if ui.button(format!("  {}  ", tr("確定"))).clicked() {
                    close = true;
                }
            });
        });
        if close || resp.should_close() {
            self.about_open = false;
            self.focus_editor();
        }
    }
}

/// Titled group of the settings dialog: a two-column grid (name | control)
fn settings_section(ui: &mut egui::Ui, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(6.0);
    ui.label(egui::RichText::new(title).strong());
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::Grid::new(("settings", title)).num_columns(2).spacing([16.0, 10.0]).min_col_width(110.0).show(ui, body);
    });
}

