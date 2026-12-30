//! Remembered tabs (`session.ini`, next to bigedit.ini): order, engine, cursor and scroll position.
//! Only the first window (the one owning the single-instance pipe) reads and writes it.
//! Big-file tabs are restored parked: the file is opened when the tab is first shown.
//! Unsaved editor documents restore from their backup (see snapshot.rs).

use crate::trf;
use super::*;

pub const FILE_NAME: &str = "session.ini";

/// One remembered tab
#[derive(Clone, Debug, PartialEq)]
pub(super) struct SavedTab {
    pub path: PathBuf,
    /// Big-file engine
    pub big: bool,
    /// Hex view (big-file engine only)
    pub hex: bool,
    /// Cursor byte offset
    pub cursor: u64,
    /// Byte offset of the first visible line
    pub top: u64,
    /// Unsaved editor document backed up in backup\ (editor engine only)
    pub snap: Option<SnapInfo>,
}

/// Backup of an unsaved editor document
#[derive(Clone, Debug, PartialEq)]
pub(super) struct SnapInfo {
    /// File name in backup\
    pub file: String,
    /// Encoding (encoding_rs name) and BOM to save with
    pub enc: String,
    pub bom: bool,
    /// The original's (time, size) when last loaded or saved: a change is asked about after restoring
    pub base: Option<(u64, u64)>,
    pub untitled: bool,
    /// Tab name (untitled documents have no path)
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Session {
    pub tabs: Vec<SavedTab>,
    pub active: usize,
}

/// session.ini in the folder of bigedit.ini
pub(super) fn path() -> Option<PathBuf> {
    Some(crate::settings::path()?.parent()?.join(FILE_NAME))
}

impl Session {
    pub fn load() -> Option<Session> {
        std::fs::read_to_string(path()?).ok().map(|s| Session::parse(&s))
    }

    /// Write through a temporary file so a crash never leaves half a list
    pub fn save(&self) -> io::Result<()> {
        let p = path().ok_or_else(|| io::Error::other("session path unknown"))?;
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = p.with_extension("ini.tmp");
        std::fs::write(&tmp, self.to_text())?;
        std::fs::rename(&tmp, &p)
    }

    /// Lines: `active = n`, `tab = E|B, hex 0|1, cursor, top, path` and for backed-up documents
    /// `tab = S, cursor, top, backup file, encoding, bom 0|1, base time|-, base size|-, untitled 0|1, name, path`
    /// (path last: it may contain the separator; empty for untitled documents)
    pub fn parse(s: &str) -> Session {
        let mut out = Session::default();
        for line in s.trim_start_matches('\u{feff}').lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k.trim() {
                "active" => out.active = v.trim().parse().unwrap_or(0),
                "tab" => {
                    if let Some(t) = parse_tab(v.trim_start()) {
                        out.tabs.push(t);
                    }
                }
                _ => {}
            }
        }
        out.active = out.active.min(out.tabs.len().saturating_sub(1));
        out
    }

    pub fn to_text(&self) -> String {
        let mut s = format!("; BigEdit tabs\nactive = {}\n", self.active);
        for t in &self.tabs {
            let p = t.path.to_string_lossy();
            if p.contains(['\n', '\r']) || t.snap.as_ref().is_some_and(|n| n.name.contains(['\n', '\r', '|'])) {
                continue;
            }
            match &t.snap {
                Some(n) => {
                    let (time, size) = n.base.map_or(("-".to_string(), "-".to_string()), |(a, b)| (a.to_string(), b.to_string()));
                    s.push_str(&format!(
                        "tab = S|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}\n",
                        t.cursor,
                        t.top,
                        n.file,
                        n.enc,
                        u8::from(n.bom),
                        time,
                        size,
                        u8::from(n.untitled),
                        n.name,
                        p
                    ));
                }
                None => s.push_str(&format!("tab = {}|{}|{}|{}|{}\n", if t.big { "B" } else { "E" }, u8::from(t.hex), t.cursor, t.top, p)),
            }
        }
        s
    }
}

fn parse_tab(v: &str) -> Option<SavedTab> {
    if v.starts_with("S|") {
        let f: Vec<&str> = v.splitn(11, '|').collect();
        let [_, cursor, top, file, enc, bom, time, size, untitled, name, path] = f[..] else { return None };
        let base = match (time.parse(), size.parse()) {
            (Ok(a), Ok(b)) => Some((a, b)),
            _ => None,
        };
        let untitled = untitled == "1";
        if file.is_empty() || file.contains(['/', '\\']) || name.is_empty() || (path.is_empty() && !untitled) {
            return None;
        }
        let snap = SnapInfo { file: file.into(), enc: enc.into(), bom: bom == "1", base, untitled, name: name.into() };
        return Some(SavedTab { path: PathBuf::from(path), big: false, hex: false, cursor: cursor.parse().ok()?, top: top.parse().ok()?, snap: Some(snap) });
    }
    let f: Vec<&str> = v.splitn(5, '|').collect();
    let [engine, hex, cursor, top, path] = f[..] else { return None };
    if path.is_empty() || !matches!(engine, "E" | "B") {
        return None;
    }
    Some(SavedTab { path: PathBuf::from(path), big: engine == "B", hex: hex == "1", cursor: cursor.parse().ok()?, top: top.parse().ok()?, snap: None })
}

/// Write state of session.ini
#[derive(Default)]
pub(super) struct SessionState {
    /// This window remembers its tabs (first window, normal start)
    pub on: bool,
    pub saved: Option<Session>,
    pub pending: Option<(Session, Instant)>,
    pub failed: bool,
    /// A background backup failed (reported once)
    pub snap_failed: bool,
}

impl App {
    /// Reopen the remembered tabs: editor tabs load in the background, big-file tabs stay parked
    pub(super) fn restore_session(&mut self) {
        let Some(s) = Session::load() else { return };
        self.session.saved = Some(s.clone());
        let limit = u64::from(self.cfg.editor_max_mb) << 20;
        let mut missing = 0;
        let snaps = self.cfg.restore_unsaved;
        for mut t in s.tabs {
            // Unsaved document: load its backup; without one, a file tab falls back to the file
            if let Some(n) = t.snap.take() {
                if snaps && snapshot::exists(&n) {
                    let untitled = n.untitled;
                    self.add_tab(Body::Loading(snapshot::start_restore(t.path, n, (t.cursor, t.top))), untitled);
                    continue;
                }
                if n.untitled {
                    continue;
                }
            }
            let body = if t.big {
                Body::parked(t)
            } else {
                match std::fs::metadata(&t.path) {
                    Err(_) => {
                        missing += 1;
                        continue;
                    }
                    // Grew past the editor limit since last time
                    Ok(m) if m.len() >= limit => Body::parked(SavedTab { big: true, hex: false, snap: None, ..t }),
                    Ok(_) => {
                        let mut l = start_loading(t.path.clone(), 0);
                        l.restore = Some((t.cursor, t.top));
                        Body::Loading(l)
                    }
                }
            };
            self.add_tab(body, false);
        }
        if !self.tabs.is_empty() {
            self.activate(s.active.min(self.tabs.len() - 1));
        }
        // New untitled documents continue after the restored numbers
        let last = self.tabs.iter().filter(|t| t.untitled).filter_map(|t| t.name().rsplit(' ').next()?.parse::<u32>().ok()).max();
        self.next_untitled = self.next_untitled.max(last.unwrap_or(0));
        if missing > 0 {
            self.msg = trf!("上次開啟的檔案有 {n} 個已不存在", n = missing);
        }
    }

    /// Open the active tab's file if it is still parked
    pub(super) fn unpark_active(&mut self) {
        let i = self.active;
        let Some(t) = self.tabs.get(i).filter(|t| !t.released) else { return };
        let Body::Parked(s, _) = &t.body else { return };
        let s = s.clone();
        self.open_big(s.path.clone(), Some(i));
        let t = &mut self.tabs[i];
        let Body::Big(d) = &mut t.body else {
            // Could not open (message already set)
            self.remove_tab(i);
            return;
        };
        d.set_cursor(s.cursor, false);
        let top = d.line_start(s.top.min(d.buf.len()));
        // open_big may have switched binary files to hex already
        if t.hex_mode != s.hex {
            self.toggle_hex();
        }
        let t = &mut self.tabs[i];
        let Body::Big(d) = &mut t.body else { return };
        if t.hex_mode {
            t.hex.reset(d);
            t.view.follow = 2;
        } else {
            t.view.top = top;
            t.view.follow = 0;
        }
    }

    /// Current tabs as remembered (untitled documents only with a backup)
    fn session_now(&self) -> Session {
        let mut s = Session::default();
        for (i, t) in self.tabs.iter().enumerate() {
            let snap = snapshot::info(t);
            if t.untitled && snap.is_none() {
                continue;
            }
            if i == self.active {
                s.active = s.tabs.len();
            }
            let path = t.path().to_path_buf();
            s.tabs.push(match &t.body {
                Body::Parked(p, _) => p.clone(),
                Body::Loading(l) => {
                    let (cursor, top) = l.restore.unwrap_or((0, 0));
                    SavedTab { path, big: false, hex: false, cursor, top, snap }
                }
                Body::Big(d) => SavedTab { path, big: true, hex: t.hex_mode, cursor: d.cursor, top: t.view.top, snap: None },
                Body::Edit(d) => SavedTab { path, big: false, hex: false, cursor: d.cursor(), top: t.view.top, snap },
            });
        }
        s.active = s.active.min(s.tabs.len().saturating_sub(1));
        s
    }

    /// Write session.ini once the tab state has been stable for CFG_DELAY
    pub(super) fn sync_session(&mut self, ctx: &egui::Context) {
        if !self.session.on || !self.cfg.restore_tabs || self.session.failed {
            return;
        }
        let now = self.session_now();
        if self.session.saved.as_ref() == Some(&now) {
            self.session.pending = None;
            return;
        }
        match &self.session.pending {
            Some((p, t)) if *p == now => {
                if t.elapsed() >= CFG_DELAY {
                    self.write_session(now);
                } else {
                    ctx.request_repaint_after(CFG_DELAY - t.elapsed());
                }
            }
            _ => {
                self.session.pending = Some((now, Instant::now()));
                ctx.request_repaint_after(CFG_DELAY);
            }
        }
    }

    /// Write now (exit)
    pub(super) fn flush_session(&mut self) {
        if self.session.on && self.cfg.restore_tabs && !self.session.failed {
            let now = self.session_now();
            if self.session.saved.as_ref() != Some(&now) {
                self.write_session(now);
            }
        }
    }

    fn write_session(&mut self, s: Session) {
        self.session.pending = None;
        match s.save() {
            Ok(()) => self.session.saved = Some(s),
            Err(e) => {
                self.session.failed = true;
                self.msg = trf!("無法儲存分頁清單 {v1}：{e}（分頁不會被記住）", v1 = FILE_NAME, e = e);
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let s = Session {
            tabs: vec![
                SavedTab { path: PathBuf::from(r"C:\a b\x|y.txt"), big: false, hex: false, cursor: 12, top: 3, snap: None },
                SavedTab { path: PathBuf::from(r"D:\big.log"), big: true, hex: true, cursor: 1 << 40, top: 99, snap: None },
                SavedTab {
                    path: PathBuf::from(r"C:\c|d.txt"),
                    big: false,
                    hex: false,
                    cursor: 5,
                    top: 0,
                    snap: Some(SnapInfo {
                        file: "c.txt@1-2.txt".into(),
                        enc: "Big5".into(),
                        bom: false,
                        base: Some((133_000_000_000_000_000, 42)),
                        untitled: false,
                        name: "c|d.txt".replace('|', "_"),
                    }),
                },
                SavedTab {
                    path: PathBuf::new(),
                    big: false,
                    hex: false,
                    cursor: 0,
                    top: 0,
                    snap: Some(SnapInfo { file: "n@3-4.txt".into(), enc: "UTF-8".into(), bom: true, base: None, untitled: true, name: "新文件 2".into() }),
                },
            ],
            active: 1,
        };
        assert_eq!(Session::parse(&s.to_text()), s);
        assert_eq!(Session::parse(&format!("\u{feff}{}", s.to_text())), s);
    }

    #[test]
    fn bad_lines_are_skipped() {
        let s = Session::parse(
            "active = 7\ntab = X|0|1|2|C:\\a\ntab = E|0|x|2|C:\\b\ntab = E|0|1|2|\njunk\ntab = B|1|5|6|C:\\ok\n\
             tab = S|1|2|f|UTF-8|0|-|-|0|n|\ntab = S|1|2|..\\f|UTF-8|0|-|-|1|n|\ntab = S|1|2|f|UTF-8",
        );
        assert_eq!(s.tabs.len(), 1);
        assert!(s.tabs[0].big && s.tabs[0].hex);
        assert_eq!(s.active, 0);
        assert_eq!(Session::parse(""), Session::default());
    }
}
