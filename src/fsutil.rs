//! 存檔相關的檔案系統工具（Windows API；其他平台退回保守行為）。

use std::io;
use std::path::{Path, PathBuf};

/// 存檔時暫存檔之外預留的空間（叢集取整、MFT 等額外開銷）
const MARGIN: u64 = 1 << 20;

/// 空間不足的資訊
#[derive(Debug, PartialEq)]
pub struct Shortfall {
    /// 需要的位元組數（含預留）
    pub need: u64,
    /// 目前可用（含可覆寫的舊暫存檔）
    pub avail: u64,
    /// 目標檔或資料夾是 NTFS 壓縮：實際佔用會比較少，不足的判斷不一定準
    pub compressed: bool,
}

/// 存檔前檢查目標所在磁碟的可用空間。
/// 存檔會先完整寫出暫存檔（與目標同一資料夾）再取代原檔，所以需要「新內容大小」的空間；
/// 原檔在取代前一直存在，不能算進可用空間。
/// `tmp` 是暫存檔路徑：上次中斷留下的舊暫存檔會被覆寫，它的大小算可用。
/// 無法取得可用空間時（非 Windows、網路磁碟不支援等）視為足夠，交給寫入時的錯誤處理。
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
    /// 取代暫存檔失敗，原檔已改名為備份檔
    const ERROR_UNABLE_TO_MOVE_REPLACEMENT_2: i32 = 1177;

    /// 對開啟的檔案設定 NTFS 壓縮
    pub fn set_compression(f: &File) -> io::Result<()> {
        let fmt = COMPRESSION_FORMAT_DEFAULT;
        let mut ret = 0u32;
        // SAFETY: handle 有效；輸入緩衝區為 2 位元組的 USHORT；同步呼叫。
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

    /// 呼叫 ReplaceFileW。成功回傳 Ok；失敗回傳 Windows 錯誤（含錯誤碼）
    pub fn replace_file(target: &Path, tmp: &Path, backup: &Path, ignore_merge: bool) -> io::Result<()> {
        const REPLACEFILE_IGNORE_MERGE_ERRORS: u32 = 0x2;
        const REPLACEFILE_IGNORE_ACL_ERRORS: u32 = 0x4;
        let flags = if ignore_merge { REPLACEFILE_IGNORE_MERGE_ERRORS | REPLACEFILE_IGNORE_ACL_ERRORS } else { 0 };
        let (t, r, b) = (wide(target), wide(tmp), wide(backup));
        // SAFETY: 三個路徑都以 NUL 結尾；保留參數為 NULL。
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
        // 資料夾路徑結尾加上分隔符號（UNC 路徑要求）
        let mut w: Vec<u16> = dir.as_os_str().encode_wide().collect();
        if w.last() != Some(&(b'\\' as u16)) && w.last() != Some(&(b'/' as u16)) {
            w.push(b'\\' as u16);
        }
        w.push(0);
        let mut avail = 0u64;
        // SAFETY: w 以 NUL 結尾；未使用的輸出參數可為 NULL。
        let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, std::ptr::null_mut(), std::ptr::null_mut()) };
        (ok != 0).then_some(avail)
    }

    pub fn is_compressed(p: &Path) -> bool {
        let w = wide(p);
        // SAFETY: w 以 NUL 結尾。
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

/// 目標檔是 NTFS 壓縮而暫存檔不是（資料夾沒壓縮）時，把暫存檔也設成壓縮。
/// 這樣寫入時佔用的空間較少，ReplaceFileW 也不必在最後才壓縮整個檔案。盡力而為，失敗不影響存檔
pub fn mirror_compression(target: &Path, tmp: &std::fs::File) {
    #[cfg(windows)]
    if is_compressed(target) && !is_compressed(&dir_of(target)) {
        let _ = win::set_compression(tmp);
    }
    #[cfg(not(windows))]
    let _ = (target, tmp);
}

/// 備份檔路徑（ReplaceFileW 用，與目標同一資料夾）。
/// 已存在的舊備份（上次異常中斷留下）不覆寫，改用下一個編號
fn backup_path(target: &Path) -> PathBuf {
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    (0..)
        .map(|i| target.with_file_name(if i == 0 { format!(".{name}.bigedit-bak") } else { format!(".{name}.bigedit-bak{i}") }))
        .find(|p| std::fs::symlink_metadata(p).is_err())
        .unwrap()
}

/// 用暫存檔取代目標檔。
/// - 目標不存在（另存成新檔）：直接改名。
/// - 目標已存在（Windows）：ReplaceFileW，保留原檔的建立時間、壓縮、加密、替代資料流、
///   權限 (ACL)、Object ID。先把原檔改名成備份，成功後刪除備份。
///
/// `ignore_merge`：無法保留屬性（權限、擁有者等）時仍然取代（REPLACEFILE_IGNORE_MERGE_ERRORS）。
///
/// 失敗時暫存檔一律保留給呼叫端處理（重試或刪除）：
/// - `Failed`：原檔保持不變。
/// - `Stranded`：原檔已改名成備份、又改不回來。暫存檔（新內容）與備份檔（舊內容）都要保留，
///   錯誤訊息中列出兩者的位置
///
/// `keep_bak`：把原檔保留為 `檔名.bak`（覆寫舊的 .bak）。原檔本身就是備份（只是改名），
/// 所以 .bak 與原檔完全相同，含屬性與替代資料流，也不需要額外空間。
pub fn replace(target: &Path, tmp: &Path, ignore_merge: bool, keep_bak: bool) -> Result<Backup, ReplaceError> {
    if std::fs::symlink_metadata(target).is_err() {
        // 另存成新檔：沒有舊內容可備份
        return std::fs::rename(tmp, target).map(|_| Backup::None).map_err(ReplaceError::Failed);
    }
    #[cfg(not(windows))]
    {
        let mut backup = Backup::None;
        if keep_bak {
            let user_bak = user_bak_path(target);
            backup = match std::fs::copy(target, &user_bak) {
                Ok(_) => Backup::Kept(user_bak),
                Err(e) => Backup::Failed(format!("無法建立備份「{}」：{e}", user_bak.display())),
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
                // rename 會覆寫既有的 .bak
                Ok(match std::fs::rename(&bak, &user_bak) {
                    Ok(()) => Backup::Kept(user_bak),
                    Err(e) => Backup::Failed(format!(
                        "無法建立備份「{}」：{e}。原檔的備份留在「{}」",
                        user_bak.display(),
                        bak.display()
                    )),
                })
            }
            Ok(()) => {
                let _ = std::fs::remove_file(&bak);
                Ok(Backup::None)
            }
            Err(e) if win::is_moved_to_backup(&e) => {
                // 原檔已改名為備份：改回來
                match std::fs::rename(&bak, target) {
                    Ok(()) => Err(ReplaceError::Failed(e)),
                    Err(e2) => Err(ReplaceError::Stranded(io::Error::other(format!(
                        "{e}；且無法還原原檔（{e2}）。原本的內容在「{}」，新內容在「{}」",
                        bak.display(),
                        tmp.display()
                    )))),
                }
            }
            Err(e) => Err(ReplaceError::Failed(e)),
        }
    }
}

/// 存檔成功後的備份狀況
#[derive(Debug, PartialEq)]
pub enum Backup {
    /// 沒有要求保留，或另存成新檔（沒有舊內容）
    None,
    /// 原檔已保留為此檔
    Kept(PathBuf),
    /// 已儲存，但無法建立 .bak（訊息說明原檔備份的位置）
    Failed(String),
}

/// 使用者可見的備份檔：`檔名.bak`
fn user_bak_path(target: &Path) -> PathBuf {
    let mut s = target.as_os_str().to_owned();
    s.push(".bak");
    PathBuf::from(s)
}

pub enum ReplaceError {
    /// 原檔不變
    Failed(io::Error),
    /// 原檔留在備份檔、新內容留在暫存檔
    Stranded(io::Error),
}

/// 錯誤可能是「無法把原檔的屬性（權限、擁有者、稽核設定等）合併到新檔」造成的。
/// ReplaceFileW 沒有專屬的錯誤碼，只能依常見的錯誤碼判斷；排除明確的其他原因（被鎖定、空間不足等）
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

/// 檔案有唯讀屬性
pub fn is_readonly(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.permissions().readonly())
}

/// 解除唯讀屬性
pub fn clear_readonly(p: &Path) -> io::Result<()> {
    let mut perm = std::fs::metadata(p)?.permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perm.set_readonly(false);
    std::fs::set_permissions(p, perm)
}

#[cfg(all(test, windows))]
mod replace_tests {
    use super::*;
    use crate::buffer::Buffer;
    use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
    use std::time::{Duration, SystemTime};

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bigedit_replace_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// 資料夾裡不能留下暫存檔或備份檔
    fn assert_clean(d: &Path) {
        let left: Vec<_> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".bigedit-"))
            .collect();
        assert!(left.is_empty(), "殘留檔案：{left:?}");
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
        // 替代資料流（例如從網路下載的 Zone.Identifier）
        let ads = PathBuf::from(format!("{}:note", p.display()));
        std::fs::write(&ads, b"stream data").unwrap();
        // 建立時間設成 2001 年
        let created = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        std::fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_created(created))
            .unwrap();
        // NTFS 壓縮（檔案系統不支援時跳過這項檢查）
        let compressed = win::set_compression(&std::fs::File::options().read(true).write(true).open(&p).unwrap()).is_ok();

        let expect = edit_and_save(&p, &p).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), expect);
        assert_eq!(std::fs::read(&ads).unwrap(), b"stream data", "替代資料流要保留");
        assert_eq!(std::fs::metadata(&p).unwrap().created().unwrap(), created, "建立時間要保留");
        if compressed {
            assert!(is_compressed(&p), "壓縮屬性要保留");
        }
        assert_clean(&d);
    }

    #[test]
    fn save_as_new_and_existing_file() {
        let d = dir("saveas");
        let p = d.join("src.txt");
        std::fs::write(&p, b"source\n").unwrap();
        // 另存成新檔：直接改名
        let new = d.join("new.txt");
        let expect = edit_and_save(&p, &new).unwrap();
        assert_eq!(std::fs::read(&new).unwrap(), expect);
        assert_eq!(std::fs::read(&p).unwrap(), b"source\n", "來源檔不變");
        // 另存覆蓋既有檔：用 ReplaceFileW，保留目標的替代資料流
        let old = d.join("old.txt");
        std::fs::write(&old, b"old").unwrap();
        std::fs::write(format!("{}:tag", old.display()), b"x").unwrap();
        let expect = edit_and_save(&p, &old).unwrap();
        assert_eq!(std::fs::read(&old).unwrap(), expect);
        assert_eq!(std::fs::read(format!("{}:tag", old.display())).unwrap(), b"x");
        assert_clean(&d);
    }

    /// 以 GUI 的流程存檔，可指定是否保留 .bak
    fn doc_save(doc: &mut crate::doc::Doc, to: Option<&Path>, keep_bak: bool) -> Result<String, String> {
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
        let mut doc = crate::doc::Doc::open(&p).unwrap();

        // 關閉（預設）：不產生 .bak
        doc.cursor = 0;
        doc.insert(b"x");
        doc_save(&mut doc, None, false).unwrap();
        assert!(!bak.exists());

        // 開啟：原檔（含替代資料流）保留為 .bak
        doc.cursor = 0;
        doc.insert(b"y");
        let m = doc_save(&mut doc, None, true).unwrap();
        assert!(m.contains("a.txt.bak"), "{m}");
        assert_eq!(std::fs::read(&p).unwrap(), b"yxv1");
        assert_eq!(std::fs::read(&bak).unwrap(), b"xv1");
        assert_eq!(std::fs::read(format!("{}:tag", bak.display())).unwrap(), b"ads");
        assert_eq!(std::fs::read(format!("{}:tag", p.display())).unwrap(), b"ads");

        // 再存一次：覆寫舊的 .bak
        doc.cursor = 0;
        doc.insert(b"z");
        doc_save(&mut doc, None, true).unwrap();
        assert_eq!(std::fs::read(&bak).unwrap(), b"yxv1");
        assert_clean(&d);

        // 另存成新檔：沒有舊內容，不產生 .bak
        let new = d.join("new.txt");
        let m = doc_save(&mut doc, Some(&new), true).unwrap();
        assert!(!m.contains(".bak"), "{m}");
        assert!(!d.join("new.txt.bak").exists());

        // .bak 無法覆寫（唯讀）：仍然存檔成功，訊息說明原檔備份的位置
        let mut doc = crate::doc::Doc::open(&p).unwrap();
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

        // 其他程式以不共用的方式開著原檔
        let lock = std::fs::File::options().read(true).share_mode(0).open(&p);
        if let Ok(lock) = lock {
            assert!(b.save(&p).is_err());
            drop(lock);
            assert_eq!(std::fs::read(&p).unwrap(), orig);
            assert_eq!(b.read(0, b.len()), expect, "失敗後文件仍可讀、修改還在");
            assert_clean(&d);
        }

        // 唯讀檔
        let mut perm = std::fs::metadata(&p).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&p, perm.clone()).unwrap();
        let r = b.save(&p);
        perm.set_readonly(false);
        std::fs::set_permissions(&p, perm).unwrap();
        assert!(r.is_err(), "唯讀檔應該存檔失敗");
        assert_eq!(std::fs::read(&p).unwrap(), orig);
        assert_eq!(b.read(0, b.len()), expect);
        assert_clean(&d);

        // 解除後可以正常存檔
        b.save(&p).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), expect);
        assert_clean(&d);
    }
}

#[cfg(all(test, windows))]
mod merge_tests {
    use super::*;
    use crate::doc::Doc;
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

    fn save(doc: &mut Doc, ignore: bool) -> Result<String, crate::doc::SaveFail> {
        let mut job = doc.start_save(None);
        let r = job.wait();
        doc.finish_save(r, job.started(), ignore)
    }

    /// 取代失敗且錯誤碼可能是屬性問題：回報可重試（暫存檔保留）；
    /// 重試仍失敗時清掉暫存檔，原檔與文件都不受影響
    #[test]
    fn retry_flow_cleans_up() {
        let d = dir("retry");
        let p = d.join("a.txt");
        std::fs::write(&p, b"old\n").unwrap();
        let user = std::env::var("USERNAME").unwrap();
        let mut doc = Doc::open(&p).unwrap();
        doc.insert(b"new ");
        // 不能刪除 / 改名原檔（檔案拒絕 D、資料夾拒絕 DC）
        if !(icacls(&p, &["/deny", &format!("{user}:(D)")]) && icacls(&d, &["/deny", &format!("{user}:(DC)")])) {
            return;
        }
        let r1 = save(&mut doc, false);
        if r1.is_ok() {
            // 此環境下權限設定沒有讓取代失敗（例如繼承了其他允許的權限）：無法測試，略過
            icacls(&d, &["/reset"]);
            let _ = std::fs::remove_dir_all(&d);
            return;
        }
        let mut retried = None;
        if let Err(f) = &r1 {
            println!("first: {} (retry={})", f.msg, f.retry.is_some());
        }
        if let Err(crate::doc::SaveFail { retry: Some(w), .. }) = r1 {
            assert!(crate::buffer::tmp_path(&p).exists(), "重試前保留暫存檔");
            retried = Some(doc.finish_save(Ok(w), std::time::Instant::now(), true));
        }
        icacls(&d, &["/reset"]);
        icacls(&p, &["/reset"]);
        if let Some(r) = retried {
            let f = r.err().expect("不是屬性問題，重試仍失敗");
            println!("retry: {}", f.msg);
            assert!(f.retry.is_none() && f.msg.contains("不保留屬性也無法取代"));
        }
        assert!(!crate::buffer::tmp_path(&p).exists(), "放棄後刪除暫存檔");
        assert_eq!(std::fs::read(&p).unwrap(), b"old\n");
        assert_eq!(doc.buf.read(0, doc.buf.len()), b"new old\n");
        assert!(doc.buf.is_dirty() && !doc.read_only);
        assert!(save(&mut doc, false).is_ok(), "權限恢復後可以存檔");
        assert_eq!(std::fs::read(&p).unwrap(), b"new old\n");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 存檔失敗後原檔也讀不到（權限在編輯期間被改）：改用救援檔繼續，內容不遺失；
    /// 之後成功存回原檔時刪除救援檔
    #[test]
    fn unreadable_original_switches_to_recover_file() {
        let d = dir("recover");
        let p = d.join("a.txt");
        std::fs::write(&p, b"old\n").unwrap();
        let mut doc = Doc::open(&p).unwrap();
        doc.insert(b"new ");
        // 開檔後才拒絕讀取權限設定（連擁有者也拒絕）：ReplaceFileW 與重新映射都會失敗
        if !icacls(&p, &["/deny", "*S-1-3-4:(RC)"]) {
            return;
        }
        let f = save(&mut doc, false).err().expect("應該失敗");
        println!("{}", f.msg);
        let f = match f.retry {
            Some(w) => doc.finish_save(Ok(w), std::time::Instant::now(), true).err().expect("重試仍失敗"),
            None => f,
        };
        assert!(f.msg.contains("目前的內容已保存在"), "{}", f.msg);
        let rec = d.join("a.txt.bigedit-recover");
        assert_eq!(std::fs::read(&rec).unwrap(), b"new old\n");
        // 文件仍可讀、維持未儲存，存檔目標仍是原檔
        assert_eq!(doc.buf.read(0, doc.buf.len()), b"new old\n");
        assert!(doc.buf.is_dirty() && !doc.read_only);
        assert_eq!(doc.path, p);
        doc.insert(b"+");
        // 使用者處理掉有問題的原檔（這種權限連擁有者都改不回來，只能刪除）後存回，救援檔刪除
        std::fs::remove_file(&p).unwrap();
        assert!(save(&mut doc, false).is_ok(), "權限恢復後可以存檔");
        assert_eq!(std::fs::read(&p).unwrap(), b"new +old\n");
        assert!(!rec.exists(), "成功存回後刪除救援檔");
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
            let free = free_space(&dir).expect("應能取得可用空間");
            assert!(free > 0);
            // 超過可用空間：回報不足
            let e = check_space(&target, &tmp, free + (1 << 30)).unwrap_err();
            assert_eq!(e.need, free + (1 << 30) + MARGIN);
            assert!(e.avail >= free - (64 << 20) && e.avail <= free + (64 << 20));
            // 舊暫存檔的大小算可用
            std::fs::write(&tmp, vec![0u8; 4 << 20]).unwrap();
            let size = free_space(&dir).unwrap() + (2 << 20) - MARGIN;
            let r = check_space(&target, &tmp, size);
            std::fs::remove_file(&tmp).unwrap();
            assert_eq!(r, Ok(()), "舊暫存檔的 4 MB 應算進可用空間");
            // 相對路徑（沒有資料夾部分）也能查
            assert!(free_space(&dir_of(Path::new("x.txt"))).is_some());
        }
    }
}
