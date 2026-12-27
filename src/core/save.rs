//! Background save: a worker thread writes a document snapshot to a tmp file; the main thread then replaces the original.

use crate::i18n::tr;
use crate::core::buffer::{SaveCtl, Text, Written};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;

pub struct SaveJob {
    ctl: Arc<SaveCtl>,
    total: u64,
    started: Instant,
    handle: Option<JoinHandle<io::Result<Written>>>,
}

impl SaveJob {
    /// Start writing the tmp file for path. The snapshot is dropped in the worker once written (no longer holds the original's mmap)
    pub fn spawn(snap: Text, path: PathBuf) -> Self {
        let ctl = Arc::new(SaveCtl::default());
        let total = snap.len();
        let c = ctl.clone();
        let handle = std::thread::spawn(move || {
            let r = snap.write_tmp(&path, &c);
            drop(snap);
            r
        });
        SaveJob { ctl, total, started: Instant::now(), handle: Some(handle) }
    }

    pub fn started(&self) -> Instant {
        self.started
    }

    /// 0.0 ~ 1.0
    pub fn progress(&self) -> f32 {
        if self.total == 0 {
            return 1.0;
        }
        (self.ctl.written.load(Ordering::Relaxed) as f64 / self.total as f64).min(1.0) as f32
    }

    /// Data written, waiting for disk sync
    pub fn syncing(&self) -> bool {
        self.ctl.syncing.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.ctl.cancel.store(true, Ordering::Relaxed);
    }

    pub fn cancelled(&self) -> bool {
        self.ctl.cancel.load(Ordering::Relaxed)
    }

    /// Returns the result once writing ends (only once). Cancelled saves return an Interrupted error
    pub fn poll(&mut self) -> Option<io::Result<Written>> {
        if !self.handle.as_ref()?.is_finished() {
            return None;
        }
        Some(self.join())
    }

    /// Wait until writing ends
    #[cfg(test)]
    pub fn wait(&mut self) -> io::Result<Written> {
        self.join()
    }

    fn join(&mut self) -> io::Result<Written> {
        match self.handle.take() {
            Some(h) => h.join().unwrap_or_else(|_| Err(io::Error::other(tr("存檔執行緒異常結束")))),
            None => Err(io::Error::other(tr("存檔已結束"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::Buffer;
    use crate::core::doc::Doc;

    fn temp(name: &str, data: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bigedit_save_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, data).unwrap();
        p
    }

    fn all(b: &Buffer) -> Vec<u8> {
        b.read(0, b.len())
    }

    #[test]
    fn background_save_writes_snapshot_and_commits() {
        let p = temp("bg.txt", &b"line\n".repeat(300_000)); // 1.5 MB, spans several CHUNKs
        let mut d = Doc::open(&p).unwrap();
        d.insert(b"HEAD\n");
        let expect = all(&d.buf);
        let mut job = d.start_save(None);
        // Read-only while saving: all edits are ignored
        assert!(d.read_only);
        d.insert(b"x");
        d.backspace();
        d.select_all();
        assert!(!d.delete_selection());
        assert!(!d.undo());
        assert_eq!(all(&d.buf), expect);
        let r = job.wait();
        assert_eq!(job.progress(), 1.0);
        assert!(d.finish_save(r, job.started(), false).is_ok());
        assert!(!d.read_only && !d.buf.is_dirty());
        assert_eq!(std::fs::read(&p).unwrap(), expect);
        assert_eq!(all(&d.buf), expect);
        assert!(!crate::core::buffer::tmp_path(&p).exists());
        // Editing works again after the save
        d.insert(b"y");
        assert!(d.buf.is_dirty());
    }

    #[test]
    fn cancel_and_drop_remove_tmp_and_keep_original() {
        let p = temp("cancel.txt", &b"abc\n".repeat(1_000_000));
        let orig = std::fs::read(&p).unwrap();
        let mut b = Buffer::open(&p).unwrap();
        b.insert(0, b"EDIT");
        // Cancel before start: guarantees interruption mid-write
        let ctl = SaveCtl::default();
        ctl.cancel.store(true, Ordering::Relaxed);
        let e = b.snapshot().write_tmp(&p, &ctl).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
        assert!(!crate::core::buffer::tmp_path(&p).exists());
        // Dropping the job mid-save: cancels and removes the tmp file
        let job = SaveJob::spawn(b.snapshot(), p.clone());
        drop(job);
        assert!(!crate::core::buffer::tmp_path(&p).exists());
        assert_eq!(std::fs::read(&p).unwrap(), orig);
        assert!(b.is_dirty());
        // Doc level: after cancel, read-only is lifted and the document stays unsaved
        let mut d = Doc::open(&p).unwrap();
        d.insert(b"Z");
        let job = d.start_save(None);
        job.cancel();
        let mut job = job;
        let r = job.wait();
        let interrupted = r.as_ref().err().map(|e| e.kind()) == Some(io::ErrorKind::Interrupted);
        let msg = d.finish_save(r, job.started(), false);
        assert!(!d.read_only);
        if interrupted {
            assert!(msg.is_err() && d.buf.is_dirty());
            assert_eq!(std::fs::read(&p).unwrap(), orig);
        }
    }

    #[test]
    fn commit_rejects_content_changed_after_snapshot() {
        let p = temp("changed.txt", b"hello\n");
        let mut b = Buffer::open(&p).unwrap();
        b.insert(0, b"1");
        let w = b.snapshot().write_tmp(&p, &SaveCtl::default()).unwrap();
        b.insert(0, b"2");
        assert!(b.commit_save(w, false).is_err());
        assert!(!crate::core::buffer::tmp_path(&p).exists());
        assert_eq!(std::fs::read(&p).unwrap(), b"hello\n");
        assert_eq!(all(&b), b"21hello\n");
        assert!(b.is_dirty());
    }

    #[test]
    fn failed_save_as_keeps_original_mapped() {
        let p = temp("src.txt", &b"original\n".repeat(1000));
        // Target is an existing directory: writing tmp succeeds, replacing fails
        let target = p.with_file_name("a_directory");
        std::fs::create_dir_all(&target).unwrap();
        let mut b = Buffer::open(&p).unwrap();
        b.wait_index();
        b.insert(0, b"NEW ");
        let expect = all(&b);
        assert!(b.save(&target).is_err());
        assert!(!crate::core::buffer::tmp_path(&target).exists());
        // Original still mapped correctly; content and edits intact
        assert_eq!(all(&b), expect);
        assert_eq!(b.line_count(), Some(1001));
        // Saving back to the original still works afterwards
        b.save(&p).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), expect);
    }
}

impl Drop for SaveJob {
    /// Dropped before finishing: cancel and delete the tmp file
    fn drop(&mut self) {
        if self.handle.is_some() {
            self.cancel();
            if let Ok(w) = self.join() {
                w.discard();
            }
        }
    }
}
