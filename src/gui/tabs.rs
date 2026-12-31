//! Tabs: per-document state, tab bar (top / bottom / left / right), close checklist.

use crate::i18n::{n_, tr};
use crate::trf;
use super::*;

/// Document engine of a tab
pub(super) enum Body {
    /// Big-file engine (mmap): big and binary files, hex view. LF-only line numbers
    Big(Doc),
    /// Editor engine (rope): CR / LF / CRLF line breaks, decoded text
    Edit(EdDoc),
    /// Editor document being read in the background
    Loading(Loading),
    /// Remembered big-file tab not opened yet (opened when shown): saved state, file name
    Parked(SavedTab, String),
}

impl Body {
    pub fn parked(s: SavedTab) -> Body {
        let name = file_name(&s.path);
        Body::Parked(s, name)
    }
}

pub(super) fn file_name(p: &std::path::Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

pub(super) struct Loading {
    pub path: PathBuf,
    pub name: String,
    pub rx: std::sync::mpsc::Receiver<io::Result<Loaded>>,
    pub started: Instant,
    /// Byte offset to put the cursor at (engine switch); applied for UTF-8 only
    pub cursor: u64,
    /// Remembered (cursor, top) in editor offsets (session restore)
    pub restore: Option<(u64, u64)>,
    /// Loading a backup of an unsaved document (session restore)
    pub snap: Option<session::SnapInfo>,
}

/// One open document and its view state
pub(super) struct Tab {
    /// Stable id (egui ids, pending actions); indices change when tabs move
    pub id: u64,
    pub body: Body,
    pub view: TextView,
    /// Binary (hex) mode (big-file engine only)
    pub hex_mode: bool,
    pub hex: HexView,
    pub find_all: FindAll,
    /// Running background save (big-file engine)
    pub saving: Option<SaveJob>,
    /// Find-all was stopped when the save started
    pub save_stopped_search: bool,
    /// keep_bak at the start of the running save
    pub save_keep_bak: bool,
    /// Close the tab once the running save succeeds
    pub close_after_save: bool,
    /// Switch engine once the running save succeeds: Some(hex afterwards)
    pub switch_after_save: Option<bool>,
    /// Hex view was entered from the editor engine: leaving hex returns to the editor
    pub hex_from_edit: bool,
    /// Ctrl+N document: no file yet, first save asks for a path
    pub untitled: bool,
    /// Quitting: unsaved changes may be dropped (unchecked in the close list)
    pub discard: bool,
    /// File time and size when last opened or saved (external change detection)
    pub stamp: Option<watch::Stamp>,
    /// File was deleted by another program and kept open: counts as unsaved
    pub missing: bool,
    /// Syntax highlighting (editor engine only)
    pub syn: ed_syntax::TabSyntax,
    /// Highlighting turned on / off for this tab (files above ed_syntax::AUTO_MAX)
    pub syn_on: Option<bool>,
    /// Parked by "release file": stays closed until the tab is clicked or shown again
    pub released: bool,
    /// Big-file tab whose file changed outside and was not reloaded: saving to it is blocked
    pub stale: bool,
    /// Backup of unsaved editor text (kept across restarts)
    pub snap: snapshot::Snap,
    /// Split view: 0 = left, 1 = right
    pub pane: u8,
}

impl Tab {
    pub fn new(id: u64, body: Body, untitled: bool) -> Self {
        Tab {
            id,
            body,
            view: TextView::focused(),
            hex_mode: false,
            hex: HexView::default(),
            find_all: FindAll::default(),
            saving: None,
            save_stopped_search: false,
            save_keep_bak: false,
            close_after_save: false,
            switch_after_save: None,
            hex_from_edit: false,
            untitled,
            discard: false,
            stamp: None,
            missing: false,
            syn: Default::default(),
            syn_on: None,
            released: false,
            stale: false,
            snap: Default::default(),
            pane: 0,
        }
    }

    /// Editor text size, if this tab uses the editor engine
    pub fn editor_len(&self) -> Option<u64> {
        match &self.body {
            Body::Edit(d) => Some(TextDoc::len(d)),
            _ => None,
        }
    }

    /// Highlighting should be on: editor tab within the size limits, global switch or this tab's choice
    pub fn syntax_wanted(&self, global: bool) -> bool {
        self.editor_len().is_some_and(|len| len <= ed_syntax::HARD_MAX && self.syn_on.unwrap_or(global && len <= ed_syntax::AUTO_MAX))
    }

    /// Remember the file's current time and size (after opening, saving, reloading); the tab matches its file again
    pub fn refresh_stamp(&mut self) {
        self.stale = false;
        self.stamp = if self.untitled { None } else { watch::Stamp::of(self.path()) };
    }

    /// A save succeeded: the tab now matches its file
    pub fn saved_ok(&mut self) {
        self.untitled = false;
        self.missing = false;
        self.refresh_stamp();
    }

    pub fn name(&self) -> &str {
        match &self.body {
            Body::Big(d) => &d.name,
            Body::Edit(d) => &d.name,
            Body::Loading(l) => &l.name,
            Body::Parked(_, n) => n,
        }
    }

    pub fn path(&self) -> &std::path::Path {
        match &self.body {
            Body::Big(d) => &d.path,
            Body::Edit(d) => &d.path,
            Body::Loading(l) => &l.path,
            Body::Parked(s, _) => &s.path,
        }
    }

    /// Big-file document, if this tab uses that engine
    pub fn big(&self) -> Option<&Doc> {
        match &self.body {
            Body::Big(d) => Some(d),
            _ => None,
        }
    }

    pub fn big_mut(&mut self) -> Option<&mut Doc> {
        match &mut self.body {
            Body::Big(d) => Some(d),
            _ => None,
        }
    }

    /// Text interface of either engine (None while loading)
    pub fn text(&self) -> Option<&dyn TextDoc> {
        match &self.body {
            Body::Big(d) => Some(d),
            Body::Edit(d) => Some(d),
            Body::Loading(_) | Body::Parked(..) => None,
        }
    }

    pub fn is_editor(&self) -> bool {
        matches!(self.body, Body::Edit(_) | Body::Loading(_))
    }

    pub fn is_dirty(&self) -> bool {
        self.missing || self.body_dirty()
    }

    /// The document itself has edits
    pub fn body_dirty(&self) -> bool {
        match &self.body {
            Body::Big(d) => d.buf.is_dirty(),
            Body::Edit(d) => d.is_dirty(),
            Body::Loading(_) | Body::Parked(..) => false,
        }
    }

    /// Tab bar text: name plus save / index / load progress
    fn label(&self) -> String {
        if let Some(j) = &self.saving {
            return trf!("{name}  儲存 {v2}%", name = self.name(), v2 = format!("{:.0}", j.progress() * 100.0));
        }
        if self.missing {
            return trf!("{name}（已刪除）", name = self.name());
        }
        match &self.body {
            Body::Big(d) => match d.buf.index_progress() {
                Some(p) => format!("{}  {:.0}%", d.name, p * 100.0),
                None => d.name.clone(),
            },
            Body::Edit(d) => d.name.clone(),
            Body::Loading(l) => trf!("{name}  載入中…", name = l.name),
            Body::Parked(_, n) => n.clone(),
        }
    }

    fn tip(&self) -> String {
        match &self.body {
            _ if self.untitled => tr("新文件（尚未存檔）").into(),
            Body::Parked(s, _) if self.released => trf!("{path}\n（已釋放檔案，點一下重新開啟）", path = s.path.display()),
            Body::Parked(s, _) => trf!("{path}\n（大檔模式，點一下開啟）", path = s.path.display()),
            _ => self.path().display().to_string(),
        }
    }
}
/// Where the tab bar is drawn
#[derive(Clone, Copy, PartialEq)]
pub(super) enum TabPos {
    Top,
    Bottom,
    Left,
    Right,
}

impl TabPos {
    pub const ALL: [(TabPos, &'static str); 4] =
        [(TabPos::Top, n_("上方")), (TabPos::Bottom, n_("下方")), (TabPos::Left, n_("左側")), (TabPos::Right, n_("右側"))];

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => TabPos::Bottom,
            2 => TabPos::Left,
            3 => TabPos::Right,
            _ => TabPos::Top,
        }
    }

    pub fn to_u8(self) -> u8 {
        self as u8
    }
}

/// Closing several tabs (or quitting) with unsaved changes: checked = save
pub(super) struct CloseList {
    pub items: Vec<(u64, bool)>,
    /// true: quit afterwards; false: close these tabs
    pub quit: bool,
    /// Clean tabs to close along with the list (close others / close right)
    pub also: Vec<u64>,
}

enum TabAction {
    Activate(usize),
    Close(usize),
    CloseOthers(usize),
    CloseAfter(usize),
    CopyPath(usize),
    Reveal(usize),
    /// Reopen with the other engine (editor <-> big file)
    Switch(usize),
    /// Close the big file's mapping, keep the tab
    Release(usize),
    Move(usize, usize),
    /// Move to the other pane of the split view
    ToOther(usize),
    /// Drag released: move to the other pane if dropped there
    Dropped(usize),
}

/// Width of the bar between the two panes
pub(super) const SPLIT_GAP: f32 = 5.0;

/// Left pane, gap, right pane of a split area
pub(super) fn split_rects(r: Rect, ratio: f32) -> (Rect, Rect, Rect) {
    let lw = ((r.width() - SPLIT_GAP) * ratio).round();
    let l = Rect::from_min_size(r.min, vec2(lw, r.height()));
    let gap = Rect::from_min_size(pos2(l.right(), r.top()), vec2(SPLIT_GAP, r.height()));
    let rr = Rect::from_min_max(pos2(gap.right(), r.top()), r.max);
    (l, gap, rr)
}

impl App {
    pub(super) fn cur(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    pub(super) fn cur_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }

    pub(super) fn tab_index(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    pub(super) fn focus_editor(&mut self) {
        if let Some(t) = self.cur_mut() {
            t.view.focus = true;
        }
    }

    pub(super) fn activate(&mut self, i: usize) {
        if i < self.tabs.len() {
            self.active = i;
            self.tabs[i].released = false;
            self.focus_editor();
        }
    }

    /// Add a tab to the focused pane and make it active. An untouched empty "new document" tab is replaced
    pub(super) fn add_tab(&mut self, body: Body, untitled: bool) -> usize {
        self.next_id += 1;
        let mut tab = Tab::new(self.next_id, body, untitled);
        tab.pane = self.focus_pane();
        let reuse = self.cur().is_some_and(|t| t.untitled && !t.is_dirty() && t.text().is_some_and(|d| d.len() == 0) && t.saving.is_none());
        if reuse && !untitled {
            self.tabs[self.active] = tab;
        } else {
            self.tabs.push(tab);
            self.active = self.tabs.len() - 1;
        }
        self.active
    }

    /// Ctrl+N
    pub(super) fn new_tab(&mut self) {
        self.next_untitled += 1;
        let mut d = EdDoc::empty(trf!("新文件 {next_untitled}", next_untitled = self.next_untitled));
        d.match_case = self.cfg.match_case;
        self.add_tab(Body::Edit(d), true);
    }

    /// Ctrl+Tab / Ctrl+Shift+Tab: within the focused pane
    pub(super) fn cycle_tab(&mut self, step: isize) {
        let p = self.focus_pane();
        let idx: Vec<usize> = (0..self.tabs.len()).filter(|&i| self.tabs[i].pane == p).collect();
        let n = idx.len() as isize;
        if n > 1 {
            let k = idx.iter().position(|&i| i == self.active).unwrap_or(0) as isize;
            self.activate(idx[(k + step).rem_euclid(n) as usize]);
        }
    }

    /// Both panes are shown
    pub(super) fn split(&self) -> bool {
        self.tabs.iter().any(|t| t.pane == 1)
    }

    /// Pane of the active tab
    pub(super) fn focus_pane(&self) -> u8 {
        self.cur().map_or(0, |t| t.pane)
    }

    /// Index of the tab shown in pane p
    pub(super) fn shown_in(&self, p: u8) -> Option<usize> {
        if self.cur().is_some_and(|t| t.pane == p) {
            return Some(self.active);
        }
        self.tab_index(self.shown[p as usize])
            .filter(|&i| self.tabs[i].pane == p)
            .or_else(|| self.tabs.iter().position(|t| t.pane == p))
    }

    /// Tab to show in place of tab i when it leaves its pane: next in the same pane, else previous
    fn neighbor_in_pane(&self, i: usize) -> Option<usize> {
        let p = self.tabs[i].pane;
        let same = |j: &usize| *j != i && self.tabs[*j].pane == p;
        (i + 1..self.tabs.len()).find(same).or_else(|| (0..i).rev().find(same))
    }

    /// Left pane is never empty while the right one has tabs; remember the tab shown in each pane
    pub(super) fn fix_panes(&mut self) {
        if !self.tabs.iter().any(|t| t.pane == 0) {
            for t in &mut self.tabs {
                t.pane = 0;
            }
        }
        for p in 0..2u8 {
            self.shown[p as usize] = self.shown_in(p).map_or(0, |i| self.tabs[i].id);
        }
    }

    /// Move tab i to the end of the other pane and focus it
    pub(super) fn move_to_other(&mut self, i: usize) {
        if i >= self.tabs.len() || self.tabs.len() < 2 {
            return;
        }
        let p = self.tabs[i].pane;
        if let Some(j) = self.neighbor_in_pane(i) {
            self.shown[p as usize] = self.tabs[j].id;
        }
        let mut t = self.tabs.remove(i);
        t.pane = 1 - p;
        self.tabs.push(t);
        self.active = self.tabs.len() - 1;
        self.fix_panes();
        self.focus_editor();
    }

    /// Focus the pane under pos (file drop)
    pub(super) fn focus_pane_at(&mut self, pos: Pos2) {
        if !self.split() {
            return;
        }
        for p in 0..2u8 {
            if self.pane_rects[p as usize].contains(pos) || self.bar_rects[p as usize].contains(pos) {
                if let Some(i) = self.shown_in(p) {
                    self.activate(i);
                }
            }
        }
    }

    /// Area a tab dragged from pane `from` would move to if released at pos
    fn drop_target(&self, from: u8, pos: Pos2) -> Option<Rect> {
        if self.tabs.len() < 2 {
            return None;
        }
        if self.split() {
            let o = (1 - from) as usize;
            return (self.pane_rects[o].contains(pos) || self.bar_rects[o].contains(pos)).then_some(self.pane_rects[o]);
        }
        let r = self.pane_rects[0];
        let right = Rect::from_min_max(pos2(r.center().x, r.top()), r.max);
        right.contains(pos).then_some(right)
    }

    /// Close a tab: asks when unsaved, waits for a running save
    pub(super) fn request_close_tab(&mut self, i: usize) {
        let Some(t) = self.tabs.get_mut(i) else { return };
        if t.saving.is_some() {
            t.close_after_save = true;
            self.msg = trf!("「{name}」儲存完成後關閉", name = t.name());
        } else if t.is_dirty() {
            self.activate(i);
            self.pending = Some(Pending::CloseTab(self.tabs[i].id));
        } else {
            self.remove_tab(i);
        }
    }

    /// Close several tabs: clean ones at once, unsaved ones through the checklist
    fn request_close_many(&mut self, idx: Vec<usize>) {
        let ids: Vec<u64> = idx.iter().filter_map(|&i| self.tabs.get(i)).map(|t| t.id).collect();
        let (dirty, clean): (Vec<u64>, Vec<u64>) = ids.into_iter().partition(|&id| {
            self.tab_index(id).is_some_and(|i| self.tabs[i].is_dirty() || self.tabs[i].saving.is_some())
        });
        if dirty.is_empty() {
            for id in clean {
                if let Some(i) = self.tab_index(id) {
                    self.remove_tab(i);
                }
            }
        } else {
            self.close_list = Some(CloseList { items: dirty.into_iter().map(|id| (id, true)).collect(), quit: false, also: clean });
        }
    }

    pub(super) fn remove_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        // Dropping the tab stops its find-all and releases its mmap
        self.tabs[i].find_all.stop();
        self.tabs[i].snap.discard();
        // Closing the active tab shows its neighbor in the same pane, else the other pane's tab
        let next = if i == self.active {
            let other = 1 - self.tabs[i].pane;
            self.neighbor_in_pane(i).or_else(|| self.shown_in(other))
        } else {
            Some(self.active)
        };
        let next_id = next.map(|j| self.tabs[j].id);
        self.tabs.remove(i);
        self.active = next_id.and_then(|id| self.tab_index(id)).unwrap_or(0);
        self.fix_panes();
        self.focus_editor();
    }

    /// Quit requested: true if it may close now, otherwise the checklist or a wait for saves is set up
    pub(super) fn request_quit(&mut self) -> bool {
        // Backed-up editor documents close without asking; a failed backup lists the tab
        self.save_snapshots_now();
        let dirty: Vec<u64> = self.tabs.iter().filter(|t| self.blocks_quit(t)).map(|t| t.id).collect();
        if !dirty.is_empty() {
            self.close_list = Some(CloseList { items: dirty.into_iter().map(|id| (id, true)).collect(), quit: true, also: Vec::new() });
            return false;
        }
        if self.tabs.iter().any(|t| t.saving.is_some()) {
            self.quit_after_save = true;
            self.msg = tr("儲存完成後關閉…").into();
            return false;
        }
        true
    }

    /// Quit waiting for saves: close once all finished, give up if any failed
    pub(super) fn poll_quit(&mut self, ctx: &egui::Context) {
        if !self.quit_after_save || self.tabs.iter().any(|t| t.saving.is_some()) {
            return;
        }
        self.quit_after_save = false;
        if self.tabs.iter().any(|t| self.blocks_quit(t)) {
            for t in &mut self.tabs {
                t.discard = false;
            }
            self.msg = tr("有檔案未儲存，已取消關閉").into();
        } else {
            self.allow_close = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    /// Checklist of unsaved tabs (quit, close others / right)
    pub(super) fn close_list_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut list) = self.close_list.take() else { return };
        let (mut save, mut discard, mut cancel) = (false, false, false);
        let frame = widgets::dialog_frame(&ctx.global_style());
        let resp = egui::Modal::new(egui::Id::unique("close_list")).frame(frame).show(ctx, |ui| {
            ui.set_width(440.0);
            let warn = ui.visuals().warn_fg_color;
            widgets::dialog_header(ui, icons::WARNING_CIRCLE, warn, tr("尚未儲存"), tr("以下檔案有未儲存的修改，勾選要儲存的檔案："));
            ui.add_space(10.0);
            egui::Frame::group(ui.style()).corner_radius(6).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    for (id, on) in &mut list.items {
                        if let Some(t) = self.tabs.iter().find(|t| t.id == *id) {
                            ui.checkbox(on, t.name()).on_hover_text(t.tip());
                        }
                    }
                });
            });
            widgets::dialog_buttons(ui, |ui| {
                cancel = widgets::dialog_button(ui, tr("取消"), false).clicked();
                discard = widgets::dialog_button(ui, tr("全部不儲存"), false).clicked();
                save = widgets::dialog_button(ui, tr("儲存勾選的檔案"), true).clicked();
            });
        });
        if cancel || resp.should_close() {
            return;
        }
        if !save && !discard {
            self.close_list = Some(list);
            return;
        }
        for (id, on) in list.items {
            let Some(i) = self.tab_index(id) else { continue };
            if save && on {
                self.activate(i);
                if self.tabs[i].saving.is_none() {
                    self.save(false);
                }
                // Not saving now: untitled save dialog cancelled or the save could not start
                let Some(i) = self.tab_index(id) else { continue };
                if !list.quit && self.tabs[i].saving.is_some() {
                    self.tabs[i].close_after_save = true;
                } else if !list.quit && self.tabs[i].is_editor() && !self.tabs[i].is_dirty() {
                    // Editor engine saved on this thread
                    self.remove_tab(i);
                }
            } else if list.quit {
                self.tabs[i].discard = true;
            } else if self.tabs[i].saving.is_some() {
                self.tabs[i].close_after_save = true;
            } else {
                self.remove_tab(i);
            }
        }
        for id in list.also {
            if let Some(i) = self.tab_index(id) {
                self.remove_tab(i);
            }
        }
        if list.quit {
            if self.tabs.iter().any(|t| t.saving.is_some()) {
                self.quit_after_save = true;
                self.msg = tr("儲存完成後關閉…").into();
            } else if !self.tabs.iter().any(|t| self.blocks_quit(t)) {
                self.allow_close = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            } else {
                for t in &mut self.tabs {
                    t.discard = false;
                }
                self.msg = tr("有檔案未儲存，已取消關閉").into();
            }
        }
    }

    /// Tab bar in its configured position (hidden while comparing)
    pub(super) fn tab_bar_panel(&mut self, ui: &mut egui::Ui) {
        if self.tabs.is_empty() {
            return;
        }
        // One id per position: egui remembers a panel's size by id, and a side panel
        // must not inherit the top bar's full width
        let max_w = (ui.available_width() * 0.5).max(100.0);
        let action = match self.tab_pos {
            TabPos::Top => egui::Panel::top("tabs_top").show(ui, |ui| self.tab_bars(ui, false)).inner,
            TabPos::Bottom => egui::Panel::bottom("tabs_bottom").show(ui, |ui| self.tab_bars(ui, false)).inner,
            TabPos::Left => egui::Panel::left("tabs_left")
                .resizable(true)
                .default_size(200.0)
                .size_range(100.0..=max_w)
                .show(ui, |ui| self.tab_bars(ui, true))
                .inner,
            TabPos::Right => egui::Panel::right("tabs_right")
                .resizable(true)
                .default_size(200.0)
                .size_range(100.0..=max_w)
                .show(ui, |ui| self.tab_bars(ui, true))
                .inner,
        };
        if let Some(a) = action {
            self.tab_action(ui.ctx(), a);
        }
    }

    /// One bar, or two when split: side by side under the panes (top / bottom), stacked (left / right)
    fn tab_bars(&mut self, ui: &mut egui::Ui, vertical: bool) -> Option<TabAction> {
        if !self.split() {
            self.bar_rects = [ui.max_rect(), Rect::NOTHING];
            return self.tab_bar(ui, vertical, 0);
        }
        let mut action = None;
        if vertical {
            let r = ui.available_rect_before_wrap();
            ui.allocate_rect(r, Sense::hover());
            let h = ((r.height() - SPLIT_GAP) / 2.0).round();
            let top = Rect::from_min_size(r.min, vec2(r.width(), h));
            let bottom = Rect::from_min_max(pos2(r.left(), top.bottom() + SPLIT_GAP), r.max);
            let line_y = top.bottom() + SPLIT_GAP / 2.0;
            ui.painter().hline(r.x_range(), line_y, ui.visuals().widgets.noninteractive.bg_stroke);
            for (p, rect) in [(0u8, top), (1u8, bottom)] {
                self.bar_rects[p as usize] = rect;
                ui.scope_builder(egui::UiBuilder::new().max_rect(rect).id_salt(("tab_bar", p)), |ui| {
                    if let Some(a) = self.tab_bar(ui, true, p) {
                        action = Some(a);
                    }
                });
            }
        } else {
            // Same split as the panes below / above (the panel spans the central area's width)
            let full = ui.max_rect();
            let h = ui.spacing().interact_size.y + 6.0;
            let r = Rect::from_min_size(ui.cursor().min, vec2(full.width(), h));
            ui.allocate_rect(r, Sense::hover());
            let (l, gap, rr) = split_rects(r, self.split_ratio);
            ui.painter().vline(gap.center().x, r.y_range(), ui.visuals().widgets.noninteractive.bg_stroke);
            for (p, rect) in [(0u8, l), (1u8, rr)] {
                self.bar_rects[p as usize] = rect;
                ui.scope_builder(egui::UiBuilder::new().max_rect(rect).id_salt(("tab_bar", p)), |ui| {
                    if let Some(a) = self.tab_bar(ui, false, p) {
                        action = Some(a);
                    }
                });
            }
        }
        action
    }

    /// Tabs of pane p
    fn tab_bar(&mut self, ui: &mut egui::Ui, vertical: bool, pane: u8) -> Option<TabAction> {
        let mut action = None;
        let mut rects = Vec::with_capacity(self.tabs.len());
        let mut dragging = None;
        let split = self.split();
        let focused = self.focus_pane() == pane;
        let shown = self.shown_in(pane);
        let mut body = |ui: &mut egui::Ui| {
            let n = self.tabs.len();
            let mine: Vec<usize> = (0..n).filter(|&i| self.tabs[i].pane == pane).collect();
            for (k, &i) in mine.iter().enumerate() {
                let t = &self.tabs[i];
                let width = vertical.then(|| ui.available_width());
                let id = ui.scope_id().with(("tab", t.id));
                let state = match shown == Some(i) {
                    true if focused => TabState::Active,
                    true => TabState::Shown,
                    false => TabState::Normal,
                };
                let (resp, close) = tab_item(ui, id, &t.label(), t.is_dirty(), state, width);
                rects.push((i, resp.rect));
                // Also while the pointer rests: the drop hint must stay visible
                if resp.dragged() {
                    dragging = Some(i);
                }
                if resp.drag_stopped() {
                    action = Some(TabAction::Dropped(i));
                }
                if close || resp.middle_clicked() {
                    action = Some(TabAction::Close(i));
                } else if resp.clicked() {
                    action = Some(TabAction::Activate(i));
                }
                let tip = t.tip();
                let untitled = t.untitled;
                let editor = t.is_editor();
                let loading = matches!(t.body, Body::Loading(_));
                let big = matches!(t.body, Body::Big(_));
                let releasable = big && !t.is_dirty() && t.saving.is_none();
                resp.on_hover_text(tip).context_menu(|ui| {
                    if ui.button(tr("關閉")).clicked() {
                        action = Some(TabAction::Close(i));
                    }
                    if ui.add_enabled(mine.len() > 1, egui::Button::new(tr("關閉其他分頁"))).clicked() {
                        action = Some(TabAction::CloseOthers(i));
                    }
                    let after = if vertical { tr("關閉下方的分頁") } else { tr("關閉右側的分頁") };
                    if ui.add_enabled(k + 1 < mine.len(), egui::Button::new(after)).clicked() {
                        action = Some(TabAction::CloseAfter(i));
                    }
                    ui.separator();
                    let r = ui.add_enabled(n > 1, egui::Button::new(tr("移到另一個檢視")));
                    if r.on_hover_text(tr("左右分割檢視：移到另一邊（也可以把分頁拖過去）")).clicked() {
                        action = Some(TabAction::ToOther(i));
                    }
                    ui.separator();
                    if ui.add_enabled(!untitled, egui::Button::new(tr("複製完整路徑"))).clicked() {
                        action = Some(TabAction::CopyPath(i));
                    }
                    if ui.add_enabled(!untitled, egui::Button::new(tr("在檔案總管中顯示"))).clicked() {
                        action = Some(TabAction::Reveal(i));
                    }
                    ui.separator();
                    let to = if editor { tr("改用大檔模式開啟") } else { tr("改用編輯器模式開啟") };
                    if ui.add_enabled(!untitled && !loading, egui::Button::new(to)).clicked() {
                        action = Some(TabAction::Switch(i));
                    }
                    if big {
                        let tip = if releasable {
                            tr("關閉檔案讓其他程式可以覆寫，分頁保留，點一下分頁重新開啟")
                        } else {
                            tr("有未儲存的修改，無法釋放")
                        };
                        let r = ui.add_enabled(releasable, egui::Button::new(tr("釋放檔案")));
                        if r.on_hover_text(tip).on_disabled_hover_text(tip).clicked() {
                            action = Some(TabAction::Release(i));
                        }
                    }
                });
            }
        };
        if vertical {
            egui::ScrollArea::vertical().id_salt(("tabs_v", pane)).auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                body(ui);
            });
        } else {
            egui::ScrollArea::horizontal().id_salt(("tabs_h", pane)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 1.0;
                    body(ui);
                });
            });
        }
        let Some(i) = dragging else { return action };
        let Some(p) = ui.ctx().pointer_interact_pos() else { return action };
        if let Some(r) = self.drop_target(pane, p) {
            // Over the other pane: show where the tab goes
            let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, ui.scope_id().with("tab_drop_hint")));
            let accent = ui.visuals().selection.bg_fill;
            painter.rect_filled(r, 0.0, accent.gamma_multiply(0.25));
            painter.rect_stroke(r.shrink(1.0), 0.0, Stroke::new(2.0, accent), egui::StrokeKind::Inside);
            let text = if split { tr("放開以移到另一個檢視") } else { tr("放開以分割成左右兩個檢視") };
            painter.text(r.center(), Align2::CENTER_CENTER, text, egui::FontId::proportional(20.0), ui.visuals().strong_text_color());
            return action;
        }
        // Drag to reorder: move once the pointer passes the middle of another tab
        // (the middle, not the edge, so tabs of different widths do not swap back and forth)
        let along = |v: Pos2| if vertical { v.y } else { v.x };
        let x = along(p);
        let Some(k) = rects.iter().position(|&(j, _)| j == i) else { return action };
        let target = (0..rects.len())
            .filter(|&m| if m > k { x > along(rects[m].1.center()) } else { m < k && x < along(rects[m].1.center()) })
            .max_by_key(|&m| m.abs_diff(k));
        if let Some(m) = target {
            action = Some(TabAction::Move(i, rects[m].0));
        }
        action
    }

    fn tab_action(&mut self, ctx: &egui::Context, a: TabAction) {
        match a {
            TabAction::Activate(i) => self.activate(i),
            TabAction::Close(i) => self.request_close_tab(i),
            TabAction::CloseOthers(i) => {
                let p = self.tabs[i].pane;
                self.request_close_many((0..self.tabs.len()).filter(|&j| j != i && self.tabs[j].pane == p).collect())
            }
            TabAction::CloseAfter(i) => {
                let p = self.tabs[i].pane;
                self.request_close_many((i + 1..self.tabs.len()).filter(|&j| self.tabs[j].pane == p).collect())
            }
            TabAction::ToOther(i) => self.move_to_other(i),
            TabAction::Dropped(i) => {
                let pos = ctx.input(|inp| inp.pointer.latest_pos());
                if pos.and_then(|p| self.drop_target(self.tabs[i].pane, p)).is_some() {
                    self.move_to_other(i);
                }
            }
            TabAction::CopyPath(i) => ctx.copy_text(self.tabs[i].path().display().to_string()),
            TabAction::Reveal(i) => reveal(self.tabs[i].path()),
            TabAction::Switch(i) => {
                let big = self.tabs[i].is_editor();
                self.switch_engine(i, big, false);
            }
            TabAction::Release(i) => self.release(i),
            TabAction::Move(i, j) => {
                let active_id = self.cur().map(|t| t.id);
                let t = self.tabs.remove(i);
                self.tabs.insert(j, t);
                if let Some(i) = active_id.and_then(|id| self.tab_index(id)) {
                    self.active = i;
                }
            }
        }
        self.fix_panes();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum TabState {
    Normal,
    /// Shown in the pane without focus (split view)
    Shown,
    Active,
}

/// Draw one tab: name, then a close slot (dot while unsaved, X on hover). Returns (tab, close clicked)
fn tab_item(ui: &mut egui::Ui, id: egui::Id, label: &str, dirty: bool, state: TabState, width: Option<f32>) -> (egui::Response, bool) {
    const PAD: f32 = 8.0;
    const X: f32 = 16.0;
    let active = state == TabState::Active;
    let h = ui.spacing().interact_size.y + 6.0;
    let color = if active { ui.visuals().strong_text_color() } else { ui.visuals().text_color() };
    let max_text = width.map_or(220.0, |w| (w - PAD * 3.0 - X).max(10.0));
    let mut job = egui::text::LayoutJob::simple_singleline(label.to_owned(), egui::TextStyle::Button.resolve(ui.style()), color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_text);
    let galley = ui.painter().layout_job(job);
    let w = width.unwrap_or(galley.size().x + PAD * 3.0 + X);
    // Interact with the stable id, not an auto id: auto ids follow position and break dragging after a reorder
    let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    let resp = ui.interact(rect, id, Sense::click_and_drag());
    let xr = Rect::from_center_size(pos2(rect.right() - PAD - X / 2.0, rect.center().y), vec2(X, X));
    let xresp = ui.interact(xr, id.with("close"), Sense::click());
    let v = ui.visuals();
    let accent = v.selection.bg_fill;
    let fill = if active {
        accent.gamma_multiply(0.3)
    } else if state == TabState::Shown {
        accent.gamma_multiply(0.12)
    } else if resp.hovered() {
        v.widgets.hovered.weak_bg_fill
    } else {
        Color32::TRANSPARENT
    };
    let p = ui.painter();
    p.rect_filled(rect, 3.0, fill);
    if active {
        // Accent edge toward the content
        let edge = if width.is_some() {
            Rect::from_min_size(rect.left_top(), vec2(3.0, rect.height()))
        } else {
            Rect::from_min_size(pos2(rect.left(), rect.bottom() - 2.0), vec2(rect.width(), 2.0))
        };
        p.rect_filled(edge, 0.0, accent);
    }
    p.galley(pos2(rect.left() + PAD, rect.center().y - galley.size().y / 2.0), galley, color);
    if dirty && !xresp.hovered() {
        p.circle_filled(xr.center(), 4.0, color);
    } else if xresp.hovered() || resp.hovered() || active {
        if xresp.hovered() {
            p.rect_filled(xr, 3.0, v.widgets.hovered.bg_fill);
        }
        let (c, r) = (xr.center(), 4.0);
        let stroke = Stroke::new(1.5, color);
        p.line_segment([c + vec2(-r, -r), c + vec2(r, r)], stroke);
        p.line_segment([c + vec2(-r, r), c + vec2(r, -r)], stroke);
    }
    (resp, xresp.clicked())
}

/// Open Explorer with the file selected
fn reveal(path: &std::path::Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
    }
    #[cfg(not(windows))]
    let _ = path;
}
