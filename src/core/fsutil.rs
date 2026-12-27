//! File system helpers for saving (Windows API; conservative fallback on other platforms).

use crate::trf;
use std::io;
use std::path::{Path, PathBuf};

/// Space reserved beyond the tmp file (cluster rounding, MFT and other overhead)
const MARGIN: u64 = 1 << 20;

/// Insufficient space details
#[derive(Debug, PartialEq)]
pub struct Shortfall {
    /// Bytes needed (including reserve)
    pub need: u64,
    /// Currently available (including an old tmp file that will be overwritten)
    pub avail: u64,
    /// Target file or folder is NTFS-compressed: actual usage is smaller, so the check may be inaccurate
    pub compressed: bool,
}

/// Check free space on the target's disk before saving.
/// Saving writes the full tmp file (same folder as the target) before replacing, so it needs the new content's size;
/// the original exists until replaced and does not count as free space.
/// `tmp` is the tmp file path: an old tmp left by an interrupted save gets overwritten, so its size counts as free.
/// If free space cannot be determined (non-Windows, unsupported network drive, ...) assume enough and rely on write errors.
pub fn check_space(target: &Path, tmp: &Path, size: u64) -> Result<(), Shortfall> {
    let Some(free) = free_space(&dir_of(target)) else { return Ok(()) };
    let reuse = std::fs::metadata(tmp).map_or(0, |m| m.len());
    let need = size.saturating_add(MARGIN);
    let avail = free.saturating_add(reuse);
    if avail >= need {
        return Ok(());
    }
    Err(Shortfall { need, avail, compressed: is_compressed(target) || is_compressed(&dir_of(target)) })
}

fn dir_of(path: &Path) -> PathBuf {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

#[cfg(windows)]
mod win {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::windows::io::AsRawHandle;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(dir: *const u16, avail_to_caller: *mut u64, total: *mut u64, total_free: *mut u64) -> i32;
        fn GetFileAttributesW(name: *const u16) -> u32;
        fn ReplaceFileW(
            replaced: *const u16,
            replacement: *const u16,
            backup: *const u16,
            flags: u32,
            exclude: *mut c_void,
            reserved: *mut c_void,
        ) -> i32;
        fn DeviceIoControl(
            dev: *mut c_void,
            code: u32,
            in_buf: *const c_void,
            in_size: u32,
            out_buf: *mut c_void,
            out_size: u32,
            returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }
    const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;
    const FILE_ATTRIBUTE_COMPRESSED: u32 = 0x800;
    const FSCTL_SET_COMPRESSION: u32 = 0x9C040;
    const COMPRESSION_FORMAT_DEFAULT: u16 = 1;
    /// Replacing with the tmp file failed after the original was renamed to the backup
    const ERROR_UNABLE_TO_MOVE_REPLACEMENT_2: i32 = 1177;

    /// Set NTFS compression on an open file
    pub fn set_compression(f: &File) -> io::Result<()> {
        let fmt = COMPRESSION_FORMAT_DEFAULT;
        let mut ret = 0u32;
        // SAFETY: valid handle; input buffer is a 2-byte USHORT; synchronous call.
        let ok = unsafe {
            DeviceIoControl(
                f.as_raw_handle(),
                FSCTL_SET_COMPRESSION,
                (&fmt as *const u16).cast(),
                2,
                std::ptr::null_mut(),
                0,
                &mut ret,
                std::ptr::null_mut(),
            )
        };
        if ok != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    /// Call ReplaceFileW. Ok on success; Windows error (with code) on failure
    pub fn replace_file(target: &Path, tmp: &Path, backup: &Path, ignore_merge: bool) -> io::Result<()> {
        const REPLACEFILE_IGNORE_MERGE_ERRORS: u32 = 0x2;
        const REPLACEFILE_IGNORE_ACL_ERRORS: u32 = 0x4;
        let flags = if ignore_merge { REPLACEFILE_IGNORE_MERGE_ERRORS | REPLACEFILE_IGNORE_ACL_ERRORS } else { 0 };
        let (t, r, b) = (wide(target), wide(tmp), wide(backup));
        // SAFETY: all three paths are NUL-terminated; reserved parameters are NULL.
        let ok = unsafe { ReplaceFileW(t.as_ptr(), r.as_ptr(), b.as_ptr(), flags, std::ptr::null_mut(), std::ptr::null_mut()) };
        if ok != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    pub fn is_moved_to_backup(e: &io::Error) -> bool {
        e.raw_os_error() == Some(ERROR_UNABLE_TO_MOVE_REPLACEMENT_2)
    }

    pub fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    pub fn free_space(dir: &Path) -> Option<u64> {
        // Folder path ends with a separator (required for UNC paths)
        let mut w: Vec<u16> = dir.as_os_str().encode_wide().collect();
        if w.last() != Some(&(b'\\' as u16)) && w.last() != Some(&(b'/' as u16)) {
            w.push(b'\\' as u16);
        }
        w.push(0);
        let mut avail = 0u64;
        // SAFETY: w is NUL-terminated; unused output parameters may be NULL.
        let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, std::ptr::null_mut(), std::ptr::null_mut()) };
        (ok != 0).then_some(avail)
    }

    pub fn is_compressed(p: &Path) -> bool {
        let w = wide(p);
        // SAFETY: w is NUL-terminated.
        let a = unsafe { GetFileAttributesW(w.as_ptr()) };
        a != INVALID_FILE_ATTRIBUTES && a & FILE_ATTRIBUTE_COMPRESSED != 0
    }
}

#[cfg(windows)]
use win::{free_space, is_compressed};

#[cfg(not(windows))]
fn free_space(_: &Path) -> Option<u64> {
    None
}

#[cfg(not(windows))]
fn is_compressed(_: &Path) -> bool {
    false
}

/// If the target is NTFS-compressed but the tmp file is not (folder uncompressed), compress the tmp file too.
/// Uses less space while writing and spares ReplaceFileW compressing the whole file at the end. Best effort; failure does not affect saving
pub fn mirror_compression(target: &Path, tmp: &std::fs::File) {
    #[cfg(windows)]
    if is_compressed(target) && !is_compressed(&dir_of(target)) {
        let _ = win::set_compression(tmp);
    }
    #[cfg(not(windows))]
    let _ = (target, tmp);
}

/// Backup file path (for ReplaceFileW, same folder as the target).
/// An existing old backup (left by an abnormal exit) is not overwritten; the next number is used
fn backup_path(target: &Path) -> PathBuf {
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    (0..)
        .map(|i| target.with_file_name(if i == 0 { format!(".{name}.bigedit-bak") } else { format!(".{name}.bigedit-bak{i}") }))
        .find(|p| std::fs::symlink_metadata(p).is_err())
        .unwrap()
}

/// Replace the target with the tmp file.
/// - Target missing (save as new file): plain rename.
/// - Target exists (Windows): ReplaceFileW, keeping creation time, compression, encryption, alternate streams,
///   permissions (ACL), Object ID. The original is renamed to a backup first and deleted on success.
///
/// `ignore_merge`: replace even if attributes (permissions, owner, ...) cannot be kept (REPLACEFILE_IGNORE_MERGE_ERRORS).
///
/// On failure the tmp file is always kept for the caller to handle (retry or delete):
/// - `Failed`: original unchanged.
/// - `Stranded`: original renamed to the backup and could not be renamed back. Keep both the tmp (new content) and backup (old content);
///   the error message lists both locations
///
/// `keep_bak`: keep the original as `name.bak` (overwriting an old .bak). The original itself is the backup (just renamed),
/// so the .bak is identical including attributes and alternate streams, and needs no extra space.
pub fn replace(target: &Path, tmp: &Path, ignore_merge: bool, keep_bak: bool) -> Result<Backup, ReplaceError> {
    if std::fs::symlink_metadata(target).is_err() {
        // Save as new file: no old content to back up
        return std::fs::rename(tmp, target).map(|_| Backup::None).map_err(ReplaceError::Failed);
    }
    #[cfg(not(windows))]
    {
        let mut backup = Backup::None;
        if keep_bak {
            let user_bak = user_bak_path(target);
            backup = match std::fs::copy(target, &user_bak) {
                Ok(_) => Backup::Kept(user_bak),
                Err(e) => Backup::Failed(trf!("無法建立備份「{v1}」：{e}", v1 = user_bak.display(), e = e)),
            };
        }
        std::fs::rename(tmp, target).map(|_| backup).map_err(ReplaceError::Failed)
    }
    #[cfg(windows)]
    {
        let bak = backup_path(target);
        match win::replace_file(target, tmp, &bak, ignore_merge) {
            Ok(()) if keep_bak => {
                let user_bak = user_bak_path(target);
                // rename overwrites an existing .bak
                Ok(match std::fs::rename(&bak, &user_bak) {
                    Ok(()) => Backup::Kept(user_bak),
                    Err(e) => Backup::Failed(trf!(
                        "無法建立備份「{bak}」：{e}。原檔的備份留在「{kept}」",
                        bak = user_bak.display(),
                        e = e,
                        kept = bak.display()
                    )),
                })
            }
            Ok(()) => {
                let _ = std::fs::remove_file(&bak);
                Ok(Backup::None)
            }
            Err(e) if win::is_moved_to_backup(&e) => {
                // Original was renamed to the backup: rename it back
                match std::fs::rename(&bak, target) {
                    Ok(()) => Err(ReplaceError::Failed(e)),
                    Err(e2) => Err(ReplaceError::Stranded(io::Error::other(trf!(
                        "{e}；且無法還原原檔（{e2}）。原本的內容在「{old}」，新內容在「{new}」",
                        e = e,
                        e2 = e2,
                        old = bak.display(),
                        new = tmp.display()
                    )))),
                }
            }
            Err(e) => Err(ReplaceError::Failed(e)),
        }
    }
}

/// Backup outcome after a successful save
#[derive(Debug, PartialEq)]
pub enum Backup {
    /// Not requested, or saved as a new file (no old content)
    None,
    /// Original kept as this file
    Kept(PathBuf),
    /// Saved, but the .bak could not be created (message says where the original backup is)
    Failed(String),
}

/// User-visible backup file: `name.bak`
fn user_bak_path(target: &Path) -> PathBuf {
    let mut s = target.as_os_str().to_owned();
    s.push(".bak");
    PathBuf::from(s)
}

pub enum ReplaceError {
    /// Original unchanged
    Failed(io::Error),
    /// Original left in the backup file, new content left in the tmp file
    Stranded(io::Error),
}

/// The error may come from failing to merge the original's attributes (permissions, owner, audit settings, ...) into the new file.
/// ReplaceFileW has no dedicated error code, so judge by common codes, excluding clear other causes (locked, disk full, ...)
pub fn may_be_merge_error(e: &io::Error) -> bool {
    const ACCESS_DENIED: i32 = 5;
    const NOT_SUPPORTED: i32 = 50;
    const INVALID_PARAMETER: i32 = 87;
    const INVALID_OWNER: i32 = 1307;
    const INVALID_PRIMARY_GROUP: i32 = 1308;
    const PRIVILEGE_NOT_HELD: i32 = 1314;
    const INVALID_ACL: i32 = 1336;
    const INVALID_SECURITY_DESCR: i32 = 1338;
    cfg!(windows)
        && matches!(
            e.raw_os_error(),
            Some(
                ACCESS_DENIED
                    | NOT_SUPPORTED
                    | INVALID_PARAMETER
                    | INVALID_OWNER
                    | INVALID_PRIMARY_GROUP
                    | PRIVILEGE_NOT_HELD
                    | INVALID_ACL
                    | INVALID_SECURITY_DESCR
            )
        )
}

/// File has the read-only attribute
pub fn is_readonly(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.permissions().readonly())
}

/// Clear the read-only attribute
pub fn clear_readonly(p: &Path) -> io::Result<()> {
    let mut perm = std::fs::metadata(p)?.permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perm.set_readonly(false);
    std::fs::set_permissions(p, perm)
}

#[cfg(all(test, windows))]
mod replace_tests {
    use super::*;
    use crate::core::buffer::Buffer;
    use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
    use std::time::{Duration, SystemTime};

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bigedit_replace_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// No tmp or backup files may be left in the folder
    fn assert_clean(d: &Path) {
        let left: Vec<_> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".bigedit-"))
            .collect();
        assert!(left.is_empty(), "leftover files: {left:?}");
    }

    fn edit_and_save(p: &Path, target: &Path) -> io::Result<Vec<u8>> {
        let mut b = Buffer::open(p)?;
        b.insert(0, b"EDITED ");
        let expect = b.read(0, b.len());
        b.save(target)?;
        assert_eq!(b.read(0, b.len()), expect);
        Ok(expect)
    }

    #[test]
    fn keeps_streams_creation_time_and_compression() {
        let d = dir("meta");
        let p = d.join("a.txt");
        std::fs::write(&p, b"hello\n".repeat(10_000)).unwrap();
        // Alternate data stream (e.g. Zone.Identifier from downloads)
        let ads = PathBuf::from(format!("{}:note", p.display()));
        std::fs::write(&ads, b"stream data").unwrap();
        // Set creation time to 2001
        let created = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        std::fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_created(created))
            .unwrap();
        // NTFS compression (check skipped if the file system does not support it)
        let compressed = win::set_compression(&std::fs::File::options().read(true).write(true).open(&p).unwrap()).is_ok();

        let expect = edit_and_save(&p, &p).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), expect);
        assert_eq!(std::fs::read(&ads).unwrap(), b"stream data", "alternate stream must be kept");
        assert_eq!(std::fs::metadata(&p).unwrap().created().unwrap(), created, "creation time must be kept");
        if compressed {
            assert!(is_compressed(&p), "compression must be kept");
        }
        assert_clean(&d);
    }

    #[test]
    fn save_as_new_and_existing_file() {
        let d = dir("saveas");
        let p = d.join("src.txt");
        std::fs::write(&p, b"source\n").unwrap();
        // Save as new file: plain rename
        let new = d.join("new.txt");
        let expect = edit_and_save(&p, &new).unwrap();
        assert_eq!(std::fs::read(&new).unwrap(), expect);
        assert_eq!(std::fs::read(&p).unwrap(), b"source\n", "source file unchanged");
        // Save over an existing file: ReplaceFileW keeps the target's alternate streams
        let old = d.join("old.txt");
        std::fs::write(&old, b"old").unwrap();
        std::fs::write(format!("{}:tag", old.display()), b"x").unwrap();
        let expect = edit_and_save(&p, &old).unwrap();
        assert_eq!(std::fs::read(&old).unwrap(), expect);
        assert_eq!(std::fs::read(format!("{}:tag", old.display())).unwrap(), b"x");
        assert_clean(&d);
    }

    /// Save via the GUI flow, optionally keeping .bak
    fn doc_save(doc: &mut crate::core::doc::Doc, to: Option<&Path>, keep_bak: bool) -> Result<String, String> {
        let mut job = doc.start_save(to);
        let r = job.wait().map(|mut w| {
            w.keep_bak = keep_bak;
            w
        });
        doc.finish_save(r, job.started(), false).map_err(|f| f.msg)
    }

    #[test]
    fn keep_bak_option() {
        let d = dir("bak");
        let p = d.join("a.txt");
        let bak = d.join("a.txt.bak");
        std::fs::write(&p, b"v1").unwrap();
        std::fs::write(format!("{}:tag", p.display()), b"ads").unwrap();
        let mut doc = crate::core::doc::Doc::open(&p).unwrap();

        // Off (default): no .bak
        doc.cursor = 0;
        doc.insert(b"x");
        doc_save(&mut doc, None, false).unwrap();
        assert!(!bak.exists());

        // On: original (with alternate streams) kept as .bak
        doc.cursor = 0;
        doc.insert(b"y");
        let m = doc_save(&mut doc, None, true).unwrap();
        assert!(m.contains("a.txt.bak"), "{m}");
        assert_eq!(std::fs::read(&p).unwrap(), b"yxv1");
        assert_eq!(std::fs::read(&bak).unwrap(), b"xv1");
        assert_eq!(std::fs::read(format!("{}:tag", bak.display())).unwrap(), b"ads");
        assert_eq!(std::fs::read(format!("{}:tag", p.display())).unwrap(), b"ads");

        // Save again: overwrite the old .bak
        doc.cursor = 0;
        doc.insert(b"z");
        doc_save(&mut doc, None, true).unwrap();
        assert_eq!(std::fs::read(&bak).unwrap(), b"yxv1");
        assert_clean(&d);

        // Save as new file: no old content, no .bak
        let new = d.join("new.txt");
        let m = doc_save(&mut doc, Some(&new), true).unwrap();
        assert!(!m.contains(".bak"), "{m}");
        assert!(!d.join("new.txt.bak").exists());

        // .bak cannot be overwritten (read-only): save still succeeds, message says where the original backup is
        let mut doc = crate::core::doc::Doc::open(&p).unwrap();
        let mut perm = std::fs::metadata(&bak).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&bak, perm).unwrap();
        doc.cursor = 0;
        doc.insert(b"w");
        let m = doc_save(&mut doc, None, true).unwrap();
        clear_readonly(&bak).unwrap();
        assert!(m.contains("無法建立備份") && m.contains(".a.txt.bigedit-bak"), "{m}");
        assert_eq!(std::fs::read(&p).unwrap(), b"wzyxv1");
        assert_eq!(std::fs::read(d.join(".a.txt.bigedit-bak")).unwrap(), b"zyxv1");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stale_backup_is_not_overwritten() {
        let d = dir("stale");
        let p = d.join("a.txt");
        std::fs::write(&p, b"data").unwrap();
        let stale = d.join(".a.txt.bigedit-bak");
        std::fs::write(&stale, b"left from crash").unwrap();
        assert_eq!(backup_path(&p), d.join(".a.txt.bigedit-bak1"));
        edit_and_save(&p, &p).unwrap();
        assert_eq!(std::fs::read(&stale).unwrap(), b"left from crash");
        std::fs::remove_file(&stale).unwrap();
        assert_clean(&d);
    }

    #[test]
    fn locked_or_readonly_target_keeps_original() {
        let d = dir("locked");
        let p = d.join("a.txt");
        std::fs::write(&p, b"original\n".repeat(1000)).unwrap();
        let orig = std::fs::read(&p).unwrap();
        let mut b = Buffer::open(&p).unwrap();
        b.insert(0, b"NEW ");
        let expect = b.read(0, b.len());

        // Another program has the original open without sharing
        let lock = std::fs::File::options().read(true).share_mode(0).open(&p);
        if let Ok(lock) = lock {
            assert!(b.save(&p).is_err());
            drop(lock);
            assert_eq!(std::fs::read(&p).unwrap(), orig);
            assert_eq!(b.read(0, b.len()), expect, "document still readable with edits after failure");
            assert_clean(&d);
        }

        // read-only file
        let mut perm = std::fs::metadata(&p).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&p, perm.clone()).unwrap();
        let r = b.save(&p);
        perm.set_readonly(false);
        std::fs::set_permissions(&p, perm).unwrap();
        assert!(r.is_err(), "saving a read-only file must fail");
        assert_eq!(std::fs::read(&p).unwrap(), orig);
        assert_eq!(b.read(0, b.len()), expect);
        assert_clean(&d);

        // Saving works after clearing it
        b.save(&p).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), expect);
        assert_clean(&d);
    }
}

#[cfg(all(test, windows))]
mod merge_tests {
    use super::*;
    use crate::core::doc::Doc;
    use std::process::Command;

    fn icacls(p: &Path, args: &[&str]) -> bool {
        Command::new("icacls").arg(p).args(args).output().is_ok_and(|o| o.status.success())
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bigedit_merge_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn save(doc: &mut Doc, ignore: bool) -> Result<String, crate::core::doc::SaveFail> {
        let mut job = doc.start_save(None);
        let r = job.wait();
        doc.finish_save(r, job.started(), ignore)
    }

    /// Replace fails with an error code that may be an attribute problem: report retryable (tmp kept);
    /// if the retry also fails, remove the tmp; original and document unaffected
    #[test]
    fn retry_flow_cleans_up() {
        let d = dir("retry");
        let p = d.join("a.txt");
        std::fs::write(&p, b"old\n").unwrap();
        let user = std::env::var("USERNAME").unwrap();
        let mut doc = Doc::open(&p).unwrap();
        doc.insert(b"new ");
        // Deny deleting / renaming the original (file denies D, folder denies DC)
        if !(icacls(&p, &["/deny", &format!("{user}:(D)")]) && icacls(&d, &["/deny", &format!("{user}:(DC)")])) {
            return;
        }
        let r1 = save(&mut doc, false);
        if r1.is_ok() {
            // Permissions did not make the replace fail here (e.g. other inherited allow rules): cannot test, skip
            icacls(&d, &["/reset"]);
            let _ = std::fs::remove_dir_all(&d);
            return;
        }
        let mut retried = None;
        if let Err(f) = &r1 {
            println!("first: {} (retry={})", f.msg, f.retry.is_some());
        }
        if let Err(crate::core::doc::SaveFail { retry: Some(w), .. }) = r1 {
            assert!(crate::core::buffer::tmp_path(&p).exists(), "tmp file kept before retry");
            retried = Some(doc.finish_save(Ok(w), std::time::Instant::now(), true));
        }
        icacls(&d, &["/reset"]);
        icacls(&p, &["/reset"]);
        if let Some(r) = retried {
            let f = r.err().expect("not an attribute problem, retry still fails");
            println!("retry: {}", f.msg);
            assert!(f.retry.is_none() && f.msg.contains("不保留屬性也無法取代"));
        }
        assert!(!crate::core::buffer::tmp_path(&p).exists(), "tmp file removed after giving up");
        assert_eq!(std::fs::read(&p).unwrap(), b"old\n");
        assert_eq!(doc.buf.read(0, doc.buf.len()), b"new old\n");
        assert!(doc.buf.is_dirty() && !doc.read_only);
        assert!(save(&mut doc, false).is_ok(), "saving works after permissions are restored");
        assert_eq!(std::fs::read(&p).unwrap(), b"new old\n");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// After a failed save the original is unreadable too (permissions changed while editing): continue from a recovery file, nothing lost;
    /// the recovery file is deleted after a later successful save to the original
    #[test]
    fn unreadable_original_switches_to_recover_file() {
        let d = dir("recover");
        let p = d.join("a.txt");
        std::fs::write(&p, b"old\n").unwrap();
        let mut doc = Doc::open(&p).unwrap();
        doc.insert(b"new ");
        // Deny read after opening (even for the owner): ReplaceFileW and remapping both fail
        if !icacls(&p, &["/deny", "*S-1-3-4:(RC)"]) {
            return;
        }
        let f = save(&mut doc, false).err().expect("must fail");
        println!("{}", f.msg);
        let f = match f.retry {
            Some(w) => doc.finish_save(Ok(w), std::time::Instant::now(), true).err().expect("retry still fails"),
            None => f,
        };
        assert!(f.msg.contains("目前的內容已保存在"), "{}", f.msg);
        let rec = d.join("a.txt.bigedit-recover");
        assert_eq!(std::fs::read(&rec).unwrap(), b"new old\n");
        // Document still readable, stays unsaved, save target is still the original
        assert_eq!(doc.buf.read(0, doc.buf.len()), b"new old\n");
        assert!(doc.buf.is_dirty() && !doc.read_only);
        assert_eq!(doc.path, p);
        doc.insert(b"+");
        // After the user deals with the broken original (such permissions cannot be reverted even by the owner; only deletion works) and saves, the recovery file is deleted
        std::fs::remove_file(&p).unwrap();
        assert!(save(&mut doc, false).is_ok(), "saving works after permissions are restored");
        assert_eq!(std::fs::read(&p).unwrap(), b"new +old\n");
        assert!(!rec.exists(), "recovery file removed after successful save");
        let left: Vec<_> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left.len(), 1, "{left:?}");
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_check() {
        let dir = std::env::temp_dir().join(format!("bigedit_fsutil_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("a.txt");
        let tmp = dir.join(".a.txt.bigedit-tmp");
        assert_eq!(check_space(&target, &tmp, 0), Ok(()));
        assert_eq!(check_space(&target, &tmp, 1 << 20), Ok(()));
        if cfg!(windows) {
            let free = free_space(&dir).expect("free space must be available");
            assert!(free > 0);
            // More than the free space: report insufficient
            let e = check_space(&target, &tmp, free + (1 << 30)).unwrap_err();
            assert_eq!(e.need, free + (1 << 30) + MARGIN);
            assert!(e.avail >= free - (64 << 20) && e.avail <= free + (64 << 20));
            // Old tmp file size counts as free
            std::fs::write(&tmp, vec![0u8; 4 << 20]).unwrap();
            let size = free_space(&dir).unwrap() + (2 << 20) - MARGIN;
            let r = check_space(&target, &tmp, size);
            std::fs::remove_file(&tmp).unwrap();
            assert_eq!(r, Ok(()), "old 4 MB tmp file must count as free space");
            // Relative paths (no folder part) also work
            assert!(free_space(&dir_of(Path::new("x.txt"))).is_some());
        }
    }
}
