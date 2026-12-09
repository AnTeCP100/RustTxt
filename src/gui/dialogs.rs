//! Dialogs: discard-changes confirmation, background save completion, about

use super::*;

impl App {
    pub(super) fn confirm_dialog(&mut self, ctx: &egui::Context) {
        if self.pending.is_none() {
            return;
        }
        let mut choice = None; // Some(true) = save, Some(false) = don't save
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
            // Background save: open / close only after success; give up if it never started (e.g. disk full)
            self.after_save = if self.saving.is_some() { self.pending.take() } else { None };
            self.pending = None;
            return;
        }
        if let Some(p) = self.pending.take() {
            self.run_pending(p, ctx);
        }
    }

    pub(super) fn run_pending(&mut self, p: Pending, ctx: &egui::Context) {
        match p {
            Pending::Open(p) => self.open_path(p),
            Pending::Quit => {
                self.allow_close = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
    }

    /// When the background save finishes writing, replace the original on the main thread
    pub(super) fn poll_save(&mut self, ctx: &egui::Context) {
        let Some(job) = self.saving.as_mut() else { return };
        let Some(r) = job.poll() else {
            ctx.request_repaint_after(Duration::from_millis(50));
            return;
        };
        let started = job.started();
        self.saving = None;
        // Find-all started during the save holds the old file's mmap; stop it before replacing
        let stopped = self.stop_find_job();
        let Some(d) = self.doc.as_mut() else { return };
        // Use the keep-.bak setting from when the save started
        let keep_bak = self.save_keep_bak;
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
                Err(crate::core::doc::SaveFail { msg: "已取消儲存，檔案未變更".into(), retry: None })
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

    pub(super) fn settings_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut shell_on) = self.settings_dlg else { return };
        let (mut save, mut cancel) = (false, false);
        let resp = egui::Modal::new(egui::Id::unique("settings")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("設定");
            ui.add_space(8.0);
            ui.checkbox(&mut shell_on, "加入檔案總管右鍵選單").on_hover_text(
                "Open with BigEdit / Queue for Comparison / Compare File / Clear Comparison Queue\n只影響目前的使用者，儲存後立即生效",
            );
            ui.add_space(8.0);
            ui.label("比對佇列：");
            let q = crate::shell::queue();
            if q.is_empty() {
                ui.label(egui::RichText::new("（空的）").weak());
            }
            for p in &q {
                ui.label(egui::RichText::new(p.display().to_string()).monospace());
            }
            if ui.add_enabled(!q.is_empty(), egui::Button::new("清除佇列")).clicked() {
                if let Err(e) = crate::shell::clear_queue() {
                    self.msg = format!("無法清除比對佇列：{e}");
                }
            }
            ui.add_space(8.0);
            if let Some(p) = crate::settings::path() {
                ui.label(egui::RichText::new(format!("設定檔：{}", p.display())).weak().small());
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                save = ui.button("  儲存  ").clicked();
                cancel = ui.button("  取消  ").clicked();
            });
        });
        self.settings_dlg = Some(shell_on);
        if save {
            if shell_on != crate::shell::is_registered() {
                let (res, done) = if shell_on {
                    (crate::shell::register(), "已加入右鍵選單")
                } else {
                    (crate::shell::unregister(), "已移除右鍵選單")
                };
                self.msg = match res {
                    Ok(()) => format!("{done}，立即生效"),
                    Err(e) => format!("無法更新右鍵選單：{e}"),
                };
            }
        }
        if save || cancel || resp.should_close() {
            self.settings_dlg = None;
            self.view.focus = true;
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
            self.view.focus = true;
        }
    }
}
