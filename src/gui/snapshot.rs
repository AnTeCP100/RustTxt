//! Unsaved editor documents kept across restarts. The full text goes to `backup\` (next to
//! session.ini) in the background a few seconds after typing stops, and before quitting.
//! session.ini refers to the file; restoring loads it in place of the original and marks the tab unsaved.
//! Big-file tabs are never backed up.

use crate::compare::encoding::Enc;
use crate::core::changes::Changes;
use crate::trf;
use super::session::SnapInfo;
use super::*;
use std::io::Write;
use std::path::Path;
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

pub const DIR: &str = "backup";
/// Quiet time after the last edit before writing
const DELAY: Duration = Duration::from_secs(3);

/// backup\ in the folder of session.ini
pub(super) fn dir() -> Option<PathBuf> {
    Some(session::path()?.parent()?.join(DIR))
}

/// Backup state of one tab
#[derive(Default)]
pub(super) struct Snap {
    /// Backup file name in DIR, once written
    pub file: Option<String>,
    /// Document version in that file
    written: Option<u64>,
    /// Last seen version and when it was first seen
    seen: Option<(u64, Instant)>,
    /// Background write: version, file name, thread
    job: Option<(u64, String, JoinHandle<io::Result<()>>)>,
    /// The last write before quitting failed: the quit checklist lists the tab
    pub failed: bool,
}

impl Snap {
    /// Restored from a backup file holding document version `ver`
    pub fn adopt(file: String, ver: u64) -> Snap {
        Snap { file: Some(file), written: Some(ver), ..Default::default() }
    }

    /// Wait for a running write
    fn finish(&mut self) -> Option<io::Error> {
        let (ver, name, h) = self.job.take()?;
        match h.join() {
            Ok(Ok(())) => {
                self.file = Some(name);
                self.written = Some(ver);
                None
            }
            Ok(Err(e)) => Some(e),
            Err(_) => Some(io::Error::other("backup thread panicked")),
        }
    }

    /// Delete the backup file (after a running write ends)
    pub fn discard(&mut self) {
        let _ = self.finish();
        if let (Some(f), Some(d)) = (self.file.take(), dir()) {
            let _ = std::fs::remove_file(d.join(&f));
            let _ = std::fs::remove_file(d.join(marks_name(&f)));
        }
        self.written = None;
        self.seen = None;
        self.failed = false;
    }
}

/// Change marks of backup `name`
fn marks_name(name: &str) -> String {
    format!("{name}.marks")
}

/// Write the change marks, then the text as UTF-8, each through a temporary file
fn write_file(dir: &Path, name: &str, rope: &ropey::Rope, marks: &str) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let m = marks_name(name);
    let mtmp = dir.join(format!("{m}.tmp"));
    std::fs::write(&mtmp, marks)?;
    std::fs::rename(&mtmp, dir.join(&m))?;
    let tmp = dir.join(format!("{name}.tmp"));
    let mut w = io::BufWriter::new(std::fs::File::create(&tmp)?);
    for c in rope.chunks() {
        w.write_all(c.as_bytes())?;
    }
    w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    std::fs::rename(&tmp, dir.join(name))
}

fn new_name(tab_id: u64, doc_name: &str) -> String {
    let stem: String = doc_name.chars().take(40).map(|c| if c.is_alphanumeric() || "._-".contains(c) { c } else { '_' }).collect();
    let ns = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("{stem}@{ns:x}-{tab_id}.txt")
}

/// Snapshot fields for session.ini, if the tab has a backup
pub(super) fn info(t: &Tab) -> Option<SnapInfo> {
    match &t.body {
        Body::Edit(d) if t.is_dirty() => Some(SnapInfo {
            file: t.snap.file.clone()?,
            enc: d.enc.encoding.name().to_string(),
            bom: d.enc.bom,
            base: t.stamp.map(watch::Stamp::to_parts),
            untitled: t.untitled,
            name: d.name.clone(),
        }),
        Body::Loading(l) => l.snap.clone(),
        _ => None,
    }
}

/// Load a backup file in the background as an editor document of `path`
pub(super) fn start_restore(path: PathBuf, s: SnapInfo, restore: (u64, u64)) -> Loading {
    let (tx, rx) = std::sync::mpsc::channel();
    let file = dir().map(|d| d.join(&s.file));
    let marks = dir().map(|d| d.join(marks_name(&s.file)));
    let enc = Enc { encoding: encoding_rs::Encoding::for_label(s.enc.as_bytes()).unwrap_or(encoding_rs::UTF_8), bom: s.bom };
    std::thread::spawn(move || {
        let r = file.ok_or_else(|| io::Error::other("backup folder unknown")).and_then(std::fs::read_to_string);
        // Missing or unreadable marks: no marks
        let changes = marks.and_then(|m| std::fs::read_to_string(m).ok()).and_then(|t| Changes::from_text(&t)).unwrap_or_default();
        let _ = tx.send(r.map(|text| crate::core::rope_doc::Loaded { rope: ropey::Rope::from_str(&text), enc, had_errors: false, changes }));
    });
    Loading { path, name: s.name.clone(), rx, started: Instant::now(), cursor: 0, restore: Some(restore), snap: Some(s) }
}

/// Backup file of a remembered tab exists
pub(super) fn exists(s: &SnapInfo) -> bool {
    dir().is_some_and(|d| d.join(&s.file).is_file())
}

impl App {
    /// This window backs up unsaved editor documents
    pub(super) fn snapshots_on(&self) -> bool {
        self.session.on && self.cfg.restore_tabs && self.cfg.restore_unsaved
    }

    /// Unsaved changes that keep the window from closing without asking
    pub(super) fn blocks_quit(&self, t: &Tab) -> bool {
        let kept = self.snapshots_on() && matches!(t.body, Body::Edit(_)) && !t.snap.failed;
        t.is_dirty() && !t.discard && !kept
    }

    /// Each frame: write changed unsaved editor documents once typing stops; delete backups no longer needed
    pub(super) fn sync_snapshots(&mut self, ctx: &egui::Context) {
        let on = self.snapshots_on();
        let Some(dir) = dir() else { return };
        for t in &mut self.tabs {
            if t.snap.job.as_ref().is_some_and(|j| j.2.is_finished()) {
                if let Some(e) = t.snap.finish() {
                    if !self.session.snap_failed {
                        self.session.snap_failed = true;
                        self.msg = trf!("無法備份未儲存的修改：{e}", e = e);
                    }
                }
            }
            if t.snap.job.is_some() {
                ctx.request_repaint_after(Duration::from_millis(100));
                continue;
            }
            let ver = match &t.body {
                Body::Edit(d) if on && t.is_dirty() => d.version(),
                // A restoring tab adopts its backup when loaded
                Body::Loading(_) => continue,
                _ => {
                    if t.snap.file.is_some() {
                        t.snap.discard();
                    }
                    continue;
                }
            };
            if t.snap.written == Some(ver) {
                continue;
            }
            let since = match t.snap.seen {
                Some((v, at)) if v == ver => at,
                _ => {
                    t.snap.seen = Some((ver, Instant::now()));
                    Instant::now()
                }
            };
            let left = DELAY.saturating_sub(since.elapsed());
            if !left.is_zero() {
                ctx.request_repaint_after(left);
                continue;
            }
            let Body::Edit(d) = &t.body else { continue };
            let name = t.snap.file.clone().unwrap_or_else(|| new_name(t.id, &d.name));
            let (rope, marks, dir, n) = (d.rope().clone(), d.changes_text(), dir.clone(), name.clone());
            t.snap.job = Some((ver, name, std::thread::spawn(move || write_file(&dir, &n, &rope, &marks))));
        }
    }

    /// Bring every backup up to date on this thread (quitting); failures are marked on the tab
    pub(super) fn save_snapshots_now(&mut self) {
        let on = self.snapshots_on();
        let dir = dir();
        for t in &mut self.tabs {
            let _ = t.snap.finish();
            let Body::Edit(d) = &t.body else { continue };
            if !on || !t.is_dirty() || t.discard {
                continue;
            }
            let ver = d.version();
            if t.snap.written == Some(ver) {
                t.snap.failed = false;
                continue;
            }
            let name = t.snap.file.clone().unwrap_or_else(|| new_name(t.id, &d.name));
            match dir.as_deref().map(|dir| write_file(dir, &name, d.rope(), &d.changes_text())) {
                Some(Ok(())) => {
                    t.snap.file = Some(name);
                    t.snap.written = Some(ver);
                    t.snap.failed = false;
                }
                _ => t.snap.failed = true,
            }
        }
    }

    /// Exit: final backups, drop the ones not needed, clear leftovers
    pub(super) fn flush_snapshots(&mut self) {
        if !self.session.on {
            return;
        }
        self.save_snapshots_now();
        let on = self.snapshots_on();
        for t in &mut self.tabs {
            let keep = match &t.body {
                Body::Edit(_) => on && t.is_dirty() && !t.discard && t.snap.written.is_some(),
                Body::Loading(_) => true,
                _ => false,
            };
            if !keep && t.snap.file.is_some() {
                t.snap.discard();
            }
        }
        self.clean_backups();
    }

    /// Delete files in backup\ that no tab refers to (first window only)
    pub(super) fn clean_backups(&self) {
        if !self.session.on {
            return;
        }
        let Some(dir) = dir() else { return };
        let Ok(rd) = std::fs::read_dir(&dir) else { return };
        let keep: Vec<String> = self
            .tabs
            .iter()
            .flat_map(|t| {
                let job = t.snap.job.as_ref().map(|j| j.1.clone());
                [t.snap.file.clone(), info(t).map(|s| s.file), job.as_ref().map(|n| format!("{n}.tmp")), job.as_ref().map(|n| format!("{}.tmp", marks_name(n))), job]
            })
            .flatten()
            .flat_map(|n| {
                let m = (!n.ends_with(".tmp")).then(|| marks_name(&n));
                [Some(n), m]
            })
            .flatten()
            .collect();
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !keep.contains(&name) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}
