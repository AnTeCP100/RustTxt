//! External change detection: when the window regains focus or another tab is shown, the active
//! tab's file time and size are compared with those remembered at open / save / reload.
//! Modified: ask to reload. Deleted: ask to keep the tab (kept tabs count as unsaved).

use crate::trf;
use super::*;
use std::time::SystemTime;

/// File modification time and size
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
}

impl Stamp {
    pub fn of(p: &std::path::Path) -> Option<Stamp> {
        Stamp::read(p).ok()
    }

    fn read(p: &std::path::Path) -> io::Result<Stamp> {
        let m = std::fs::metadata(p)?;
        Ok(Stamp { modified: m.modified().ok(), len: m.len() })
    }

    /// (modification time in ns since 1970, 0 = unknown; size) for session.ini
    pub fn to_parts(self) -> (u64, u64) {
        let ns = self.modified.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as u64);
        (ns, self.len)
    }

    pub fn from_parts(ns: u64, len: u64) -> Stamp {
        let modified = (ns != 0).then(|| SystemTime::UNIX_EPOCH + std::time::Duration::from_nanos(ns));
        Stamp { modified, len }
    }
}

#[derive(Default)]
pub(super) struct WatchState {
    /// Window had focus last frame
    focused: bool,
    /// Tab already checked since the window got focus
    checked: Option<u64>,
}

enum Change {
    Modified(Stamp),
    Deleted,
}

impl App {
    /// Check the active tab once per focus gain / tab switch; ask when its file changed
    pub(super) fn watch_files(&mut self, ctx: &egui::Context) {
        let focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
        if focused && !self.watch.focused {
            self.watch.checked = None;
        }
        self.watch.focused = focused;
        let busy = self.compare.is_some()
            || self.bin.is_some()
            || self.pending.is_some()
            || self.close_list.is_some()
            || self.settings_dlg.is_some()
            || self.about_open;
        if !focused || busy {
            return;
        }
        let Some(t) = self.tabs.get_mut(self.active) else { return };
        if self.watch.checked == Some(t.id) {
            return;
        }
        self.watch.checked = Some(t.id);
        // Loading / parked tabs take a fresh stamp when opened; a saving tab updates it when done
        if t.untitled || t.saving.is_some() || matches!(t.body, Body::Loading(_) | Body::Parked(..)) {
            return;
        }
        let change = match Stamp::read(t.path()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if t.missing {
                    return;
                }
                Change::Deleted
            }
            // Network or permission problems: say nothing
            Err(_) => return,
            Ok(s) if t.missing => Change::Modified(s),
            Ok(s) if t.stamp.is_none() => {
                t.stamp = Some(s);
                return;
            }
            Ok(s) if t.stamp == Some(s) => return,
            Ok(s) => Change::Modified(s),
        };
        let i = self.active;
        match change {
            Change::Modified(s) => self.ask_reload(i, s),
            Change::Deleted => self.ask_keep(i),
        }
    }

    fn ask_reload(&mut self, i: usize, now: Stamp) {
        let t = &self.tabs[i];
        let q = if t.body_dirty() {
            trf!("「{name}」已被其他程式修改。\n\n要重新載入嗎？目前未儲存的修改會遺失。", name = t.name())
        } else {
            trf!("「{name}」已被其他程式修改。\n\n要重新載入嗎？", name = t.name())
        };
        if ask_yes_no(&q) {
            self.reload(i);
        } else {
            // Ask again only after the next change
            let t = &mut self.tabs[i];
            t.stamp = Some(now);
            if !t.is_editor() {
                t.stale = true;
                self.msg = trf!("「{name}」未重新載入，之後只能另存新檔", name = t.name());
            }
        }
    }

    /// Close a clean big-file tab's mapping so other programs can rewrite the file; reopened when shown
    pub(super) fn release(&mut self, i: usize) {
        let Some(t) = self.tabs.get(i) else { return };
        if !matches!(t.body, Body::Big(_)) || t.is_dirty() || t.saving.is_some() {
            return;
        }
        let name = t.name().to_string();
        self.park_big(i);
        self.tabs[i].released = true;
        self.msg = trf!("已釋放「{name}」，點一下分頁重新開啟", name = name);
    }

    /// Replace a big-file tab with a parked one keeping cursor, scroll and hex view
    fn park_big(&mut self, i: usize) {
        let t = &mut self.tabs[i];
        let path = t.path().to_path_buf();
        let (cursor, top) = t.text().map_or((0, 0), |d| (d.cursor(), t.view.top));
        let hex = t.hex_mode;
        t.find_all.stop();
        t.find_all = FindAll::default();
        t.missing = false;
        t.stale = false;
        t.hex_mode = false;
        t.hex = HexView::default();
        t.view = TextView::focused();
        t.body = Body::parked(SavedTab { path, big: true, hex, cursor, top, snap: None });
    }

    fn ask_keep(&mut self, i: usize) {
        let t = &self.tabs[i];
        let name = t.name().to_string();
        let q = if t.body_dirty() {
            trf!("「{name}」已被其他程式刪除。\n\n要保留在編輯器中嗎？選「否」會關閉分頁，未儲存的修改會遺失。", name = name)
        } else {
            trf!("「{name}」已被其他程式刪除。\n\n要保留在編輯器中嗎？", name = name)
        };
        if ask_yes_no(&q) {
            let t = &mut self.tabs[i];
            t.missing = true;
            t.stamp = None;
            self.msg = trf!("已保留「{name}」，存檔時會重新建立檔案", name = name);
        } else {
            self.remove_tab(i);
        }
    }

    /// Read tab i again from disk with the same engine, keeping cursor, scroll and hex view
    fn reload(&mut self, i: usize) {
        let t = &mut self.tabs[i];
        let name = t.name().to_string();
        if !t.is_editor() {
            // Opened by unpark_active with the remembered position, like a restored tab
            self.park_big(i);
            self.activate(i);
            self.unpark_active();
        } else {
            let path = t.path().to_path_buf();
            let (cursor, top) = t.text().map_or((0, 0), |d| (d.cursor(), t.view.top));
            t.find_all.stop();
            t.find_all = FindAll::default();
            t.missing = false;
            let mut l = start_loading(path, 0);
            l.restore = Some((cursor, top));
            t.body = Body::Loading(l);
        }
        self.msg = trf!("已重新載入「{name}」", name = name);
    }
}
