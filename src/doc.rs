//! 與介面無關的編輯邏輯：游標、選取、行列幾何、編輯、搜尋、跳行。
//! 終端機版 (editor.rs) 與圖形版 (gui.rs) 共用。

use crate::buffer::{Buffer, CommitError, Written};
use crate::fsutil::Backup;
use crate::pattern::Pattern;
use crate::save::SaveJob;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;
use unicode_width::UnicodeWidthChar;

pub const TAB: usize = 4;
/// 單行最多讀取的位元組數（避免超長單行拖慢）
pub const MAX_LINE_READ: u64 = 4 << 20;
/// 複製/剪下到剪貼簿的上限
pub const MAX_CLIPBOARD: u64 = 64 << 20;

#[derive(PartialEq, Clone, Copy)]
enum EditKind {
    None,
    Insert,
    Delete,
    Overwrite,
}

/// 解析十六進位字串（可含空白，例如 "4A 6F 0d0a"）
pub fn parse_hex(s: &str) -> Result<Vec<u8>, String> {
    let digits: Vec<u8> = s
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_digit(16).map(|v| v as u8).ok_or_else(|| format!("「{c}」不是十六進位數字")))
        .collect::<Result<_, _>>()?;
    if digits.len() % 2 != 0 {
        return Err("十六進位位數必須是偶數".into());
    }
    Ok(digits.chunks(2).map(|p| p[0] << 4 | p[1]).collect())
}

/// 把位元組轉成 "4A 6F 68" 形式
pub fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(&format!("{b:02X}"));
    }
    s
}

/// 解碼 b[i..] 的一個 UTF-8 字元；無效位元組回傳 (None, 1)。
pub fn decode(b: &[u8], i: usize) -> (Option<char>, usize) {
    let lead = b[i];
    let l = match lead {
        0x00..=0x7F => return (Some(lead as char), 1),
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => return (None, 1),
    };
    if i + l <= b.len() {
        if let Ok(s) = std::str::from_utf8(&b[i..i + l]) {
            return (s.chars().next(), l);
        }
    }
    (None, 1)
}

/// 字元佔用的欄數（Tab 依目前欄位對齊）
pub fn char_width(c: Option<char>, col: usize) -> usize {
    match c {
        Some('\t') => TAB - col % TAB,
        Some(c) if c.is_control() => 1,
        Some(c) => c.width().unwrap_or(1),
        None => 1,
    }
}

pub fn human(n: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{n} B") } else { format!("{v:.2} {}", units[u]) }
}

pub struct Doc {
    pub buf: Buffer,
    pub path: PathBuf,
    pub name: String,
    pub cursor: u64,
    /// 選取的另一端；None 表示沒有選取
    pub anchor: Option<u64>,
    pub want_col: Option<usize>,
    pub last_search: String,
    /// last_search 是十六進位位元組（如 "FF D8"）而非文字
    pub search_hex: bool,
    /// 搜尋時大小寫需一致（預設不分大小寫，只影響英文字母；十六進位搜尋一律完全相同）
    pub match_case: bool,
    /// 二進位模式：游標移動與刪除以單一位元組為單位（不理會 UTF-8 / CRLF）
    pub raw: bool,
    /// 唯讀（背景存檔期間）：所有編輯方法都不做事
    pub read_only: bool,
    pub newline: &'static [u8],
    last_edit: EditKind,
    last_edit_pos: u64,
}

impl Doc {
    pub fn open(path: &Path) -> io::Result<Self> {
        let buf = Buffer::open(path)?;
        let head = buf.read(0, 1 << 16);
        let newline: &'static [u8] = match memchr::memchr(b'\n', &head) {
            Some(p) if p > 0 && head[p - 1] == b'\r' => b"\r\n",
            Some(_) => b"\n",
            None if cfg!(windows) => b"\r\n",
            None => b"\n",
        };
        let path = path.to_path_buf();
        Ok(Doc {
            name: file_name(&path),
            buf,
            path,
            cursor: 0,
            anchor: None,
            want_col: None,
            last_search: String::new(),
            search_hex: false,
            match_case: false,
            raw: false,
            read_only: false,
            newline,
            last_edit: EditKind::None,
            last_edit_pos: 0,
        })
    }

    /// 檔案開頭 64 KB 內含有 NUL 位元組時，視為二進位檔
    pub fn looks_binary(&self) -> bool {
        memchr::memchr(0, &self.buf.read(0, 1 << 16)).is_some()
    }

    // ---------- 行與字元的幾何 ----------

    pub fn line_start(&self, off: u64) -> u64 {
        self.buf.rfind_byte(b'\n', off).map_or(0, |p| p + 1)
    }

    /// 行內容的結尾（不含 \r\n / \n）
    pub fn line_end(&self, off: u64) -> u64 {
        match self.buf.find_byte(b'\n', off) {
            Some(nl) if nl > off && self.buf.byte_at(nl - 1) == Some(b'\r') => nl - 1,
            Some(nl) => nl,
            None => self.buf.len(),
        }
    }

    pub fn next_line(&self, off: u64) -> Option<u64> {
        self.buf.find_byte(b'\n', off).map(|p| p + 1)
    }

    pub fn move_lines(&self, mut ls: u64, n: i64) -> u64 {
        if n > 0 {
            for _ in 0..n {
                match self.next_line(ls) {
                    Some(x) => ls = x,
                    None => break,
                }
            }
        } else {
            for _ in 0..(-n) {
                if ls == 0 {
                    break;
                }
                ls = self.line_start(ls - 1);
            }
        }
        ls
    }

    /// 從行首 ls 到 off 的顯示欄數
    pub fn col_of(&self, ls: u64, off: u64) -> usize {
        let bytes = self.buf.read(ls.max(off.saturating_sub(MAX_LINE_READ)), off);
        let (mut col, mut i) = (0, 0);
        while i < bytes.len() {
            let (c, l) = decode(&bytes, i);
            col += char_width(c, col);
            i += l;
        }
        col
    }

    /// 行首 ls 這一行中，顯示欄位 want 對應的位移（落在字元中間時取左邊）
    pub fn offset_at_col(&self, ls: u64, want: usize) -> u64 {
        let le = self.line_end(ls);
        let bytes = self.buf.read(ls, le.min(ls + ((want as u64 + 1) * 16).min(MAX_LINE_READ)));
        let (mut col, mut i) = (0, 0);
        while i < bytes.len() && col < want {
            let (c, l) = decode(&bytes, i);
            let cw = char_width(c, col);
            if col + cw > want {
                break;
            }
            col += cw;
            i += l;
        }
        ls + i as u64
    }

    pub fn prev_char(&self, off: u64) -> u64 {
        if off == 0 {
            return 0;
        }
        if self.raw {
            return off - 1;
        }
        if off >= 2 && self.buf.byte_at(off - 1) == Some(b'\n') && self.buf.byte_at(off - 2) == Some(b'\r') {
            return off - 2;
        }
        let a = off.saturating_sub(4);
        let bytes = self.buf.read(a, off);
        let mut i = bytes.len() - 1;
        while i > 0 && bytes[i] & 0xC0 == 0x80 {
            i -= 1;
        }
        if std::str::from_utf8(&bytes[i..]).is_ok() { a + i as u64 } else { off - 1 }
    }

    pub fn next_char(&self, off: u64) -> u64 {
        if off >= self.buf.len() {
            return off;
        }
        if self.raw {
            return off + 1;
        }
        let bytes = self.buf.read(off, off + 4);
        if bytes[0] == b'\r' && bytes.get(1) == Some(&b'\n') {
            return off + 2;
        }
        off + decode(&bytes, 0).1 as u64
    }

    // ---------- 游標與選取 ----------

    /// 移動游標；extend 為 true 時延伸選取範圍
    pub fn set_cursor(&mut self, pos: u64, extend: bool) {
        let pos = pos.min(self.buf.len());
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
        } else {
            self.anchor = None;
        }
        self.cursor = pos;
        if self.anchor == Some(self.cursor) && !extend {
            self.anchor = None;
        }
    }

    /// 目前選取範圍 [a, b)；沒有選取或範圍為空時回傳 None
    pub fn selection(&self) -> Option<(u64, u64)> {
        let a = self.anchor?;
        let (s, e) = if a < self.cursor { (a, self.cursor) } else { (self.cursor, a) };
        (s < e).then_some((s, e))
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.cursor = self.buf.len();
    }

    /// 選取的文字（超過 MAX_CLIPBOARD 時回傳 Err）
    pub fn selected_text(&self) -> Option<Result<String, String>> {
        let (s, e) = self.selection()?;
        if e - s > MAX_CLIPBOARD {
            return Some(Err(format!("選取範圍 {} 太大，上限 {}", human(e - s), human(MAX_CLIPBOARD))));
        }
        Some(Ok(String::from_utf8_lossy(&self.buf.read(s, e)).into_owned()))
    }

    pub fn move_vert(&mut self, n: i64, extend: bool) {
        let cls = self.line_start(self.cursor);
        let want = self.want_col.unwrap_or_else(|| self.col_of(cls, self.cursor));
        let target = self.move_lines(cls, n);
        let pos = self.offset_at_col(target, want);
        self.set_cursor(pos, extend);
        self.want_col = Some(want);
    }

    // ---------- 編輯 ----------

    fn begin_edit(&mut self, kind: EditKind) {
        if self.last_edit != kind || self.cursor != self.last_edit_pos {
            self.buf.checkpoint(self.cursor);
        }
        self.last_edit = kind;
    }

    /// 結束目前的連續編輯（下一個編輯會建立新的復原點）
    pub fn break_undo_group(&mut self) {
        self.last_edit = EditKind::None;
    }

    /// 刪除選取範圍；有刪除時回傳 true
    pub fn delete_selection(&mut self) -> bool {
        if self.read_only { return false; }
        let Some((s, e)) = self.selection() else {
            self.anchor = None;
            return false;
        };
        self.buf.checkpoint(self.cursor);
        self.buf.delete(s, e);
        self.cursor = s;
        self.anchor = None;
        self.last_edit = EditKind::None;
        true
    }

    pub fn insert(&mut self, text: &[u8]) {
        if self.read_only { return; }
        if self.delete_selection() {
            // 與刪除選取合為同一個復原點
            self.last_edit = EditKind::Insert;
            self.last_edit_pos = self.cursor;
        }
        if text.is_empty() {
            return;
        }
        self.begin_edit(EditKind::Insert);
        self.buf.insert(self.cursor, text);
        self.cursor += text.len() as u64;
        self.last_edit_pos = self.cursor;
    }

    /// 覆寫：以 bytes 取代游標處的位元組（超出檔尾的部分直接附加）。
    /// 有選取時從選取起點開始覆寫。advance 為 true 時游標移到覆寫內容之後。
    pub fn overwrite(&mut self, bytes: &[u8], advance: bool) {
        if self.read_only { return; }
        if bytes.is_empty() {
            return;
        }
        if let Some((s, _)) = self.selection() {
            self.cursor = s;
            self.last_edit = EditKind::None;
        }
        self.anchor = None;
        self.begin_edit(EditKind::Overwrite);
        let end = (self.cursor + bytes.len() as u64).min(self.buf.len());
        self.buf.delete(self.cursor, end);
        self.buf.insert(self.cursor, bytes);
        if advance {
            self.cursor += bytes.len() as u64;
        }
        self.last_edit_pos = self.cursor;
    }

    /// 選取範圍的原始位元組（超過 limit 時回傳 Err）
    pub fn selected_bytes(&self, limit: u64) -> Option<Result<Vec<u8>, String>> {
        let (s, e) = self.selection()?;
        if e - s > limit {
            return Some(Err(format!("選取範圍 {} 太大，上限 {}", human(e - s), human(limit))));
        }
        Some(Ok(self.buf.read(s, e)))
    }

    pub fn insert_newline(&mut self) {
        let nl = self.newline;
        self.insert(nl);
        self.last_edit = EditKind::None;
    }

    pub fn backspace(&mut self) {
        if self.read_only { return; }
        if self.delete_selection() || self.cursor == 0 {
            return;
        }
        let p = self.prev_char(self.cursor);
        self.begin_edit(EditKind::Delete);
        self.buf.delete(p, self.cursor);
        self.cursor = p;
        self.last_edit_pos = p;
    }

    pub fn delete_forward(&mut self) {
        if self.read_only { return; }
        if self.delete_selection() {
            return;
        }
        let e = self.next_char(self.cursor);
        if e > self.cursor {
            self.begin_edit(EditKind::Delete);
            self.buf.delete(self.cursor, e);
            self.last_edit_pos = self.cursor;
        }
    }

    pub fn undo(&mut self) -> bool {
        if self.read_only { return false; }
        let r = self.buf.undo(self.cursor);
        self.after_history(r)
    }

    pub fn redo(&mut self) -> bool {
        if self.read_only { return false; }
        let r = self.buf.redo(self.cursor);
        self.after_history(r)
    }

    fn after_history(&mut self, r: Option<u64>) -> bool {
        self.last_edit = EditKind::None;
        self.anchor = None;
        match r {
            Some(c) => {
                self.cursor = c.min(self.buf.len());
                true
            }
            None => false,
        }
    }

    // ---------- 搜尋 / 跳行 / 存檔 ----------

    /// 搜尋 last_search；找到時選取結果並回傳狀態訊息
    pub fn find_next(&mut self, include_cursor: bool) -> Result<String, String> {
        self.find_dir(true, include_cursor)
    }

    /// 向上搜尋 last_search（從目前選取/游標往前找，到檔頭後從檔尾繼續）
    pub fn find_prev(&mut self) -> Result<String, String> {
        self.find_dir(false, false)
    }

    /// 目前的搜尋條件（十六進位一律大小寫需一致）
    pub fn search_pattern(&self) -> Result<Pattern, String> {
        if self.search_hex {
            Ok(Pattern::exact(&parse_hex(&self.last_search)?))
        } else {
            Ok(Pattern::new(self.last_search.as_bytes(), self.match_case))
        }
    }

    fn find_dir(&mut self, forward: bool, include_cursor: bool) -> Result<String, String> {
        if self.last_search.trim().is_empty() {
            return Err("請先輸入搜尋字串".into());
        }
        let needle = self.search_pattern()?;
        let t = Instant::now();
        let base = self.selection().map_or(self.cursor, |(s, _)| s);
        // 繞回時只搜尋第一輪沒掃過的範圍，找不到時整份檔案只掃一次
        let n = needle.len() as u64;
        let (hit, wrapped) = if forward {
            // 第一輪：起點 >= from；第二輪：起點 < from
            let from = if include_cursor { base } else { base + 1 };
            match self.buf.find_pat(&needle, from, u64::MAX) {
                Some(p) => (Some(p), false),
                None => (self.buf.find_pat(&needle, 0, from + n - 1), true),
            }
        } else {
            // 第一輪：起點 < base；第二輪：起點 >= base
            match self.buf.rfind_pat(&needle, 0, base + n - 1) {
                Some(p) => (Some(p), false),
                None => (self.buf.rfind_pat(&needle, base, self.buf.len()), true),
            }
        };
        match hit {
            Some(p) => {
                self.anchor = Some(p);
                self.cursor = p + needle.len() as u64;
                self.want_col = None;
                Ok(format!(
                    "找到 \"{}\"{} ({:.1} ms)",
                    self.last_search,
                    match (wrapped, forward) {
                        (false, _) => "",
                        (true, true) => " (已從檔頭繼續)",
                        (true, false) => " (已從檔尾繼續)",
                    },
                    t.elapsed().as_secs_f64() * 1000.0
                ))
            }
            None => Err(format!("找不到 \"{}\"", self.last_search)),
        }
    }

    /// 跳到行號（1-based）或百分比（如 "50%"）
    pub fn goto(&mut self, input: &str) -> Result<(), String> {
        let s = input.trim();
        let target = if let Some(p) = s.strip_suffix('%') {
            let v: f64 = p.trim().parse().map_err(|_| "格式錯誤".to_string())?;
            let off = (self.buf.len() as f64 * v.clamp(0.0, 100.0) / 100.0) as u64;
            self.line_start(off.min(self.buf.len()))
        } else {
            let n: u64 = s.parse().map_err(|_| "格式錯誤".to_string())?;
            self.buf
                .offset_of_line(n.saturating_sub(1))
                .ok_or_else(|| "行索引尚在建立中，可先用百分比跳轉，例如 50%".to_string())?
        };
        self.set_cursor(target, false);
        self.want_col = None;
        Ok(())
    }

    /// 二進位模式跳轉：位移（十進位、0x 開頭為十六進位）或百分比
    pub fn goto_offset(&mut self, input: &str) -> Result<(), String> {
        let s = input.trim();
        let len = self.buf.len();
        let target = if let Some(p) = s.strip_suffix('%') {
            let v: f64 = p.trim().parse().map_err(|_| "格式錯誤".to_string())?;
            (len as f64 * v.clamp(0.0, 100.0) / 100.0) as u64
        } else if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            u64::from_str_radix(h.trim(), 16).map_err(|_| "格式錯誤".to_string())?
        } else {
            s.parse().map_err(|_| "格式錯誤".to_string())?
        };
        self.set_cursor(target.min(len), false);
        self.want_col = None;
        Ok(())
    }

    /// 開始背景存檔；path 為 None 時存回原檔。存檔期間文件唯讀，結束後呼叫 finish_save
    pub fn start_save(&mut self, path: Option<&Path>) -> SaveJob {
        let path = path.map_or_else(|| self.path.clone(), Path::to_path_buf);
        self.read_only = true;
        self.last_edit = EditKind::None;
        SaveJob::spawn(self.buf.snapshot(), path)
    }

    /// 背景寫入結束後取代原檔（主執行緒）。呼叫前必須先釋放其他持有舊檔 mmap 的快照。
    /// `ignore_merge`：無法保留原檔屬性時仍然取代（使用者確認後重試用）
    pub fn finish_save(&mut self, r: io::Result<Written>, started: Instant, ignore_merge: bool) -> Result<String, SaveFail> {
        self.read_only = false;
        let fail = |msg: String| SaveFail { msg, retry: None };
        let w = match r {
            Ok(w) => w,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(fail("已取消儲存，檔案未變更".into())),
            Err(e) => return Err(fail(format!("儲存失敗: {e}"))),
        };
        let path = w.path().to_path_buf();
        match self.buf.commit_save(w, ignore_merge) {
            Ok(backup) => {
                self.name = file_name(&path);
                self.path = path;
                let mut m = format!("已儲存 ({:.0} ms)", started.elapsed().as_secs_f64() * 1000.0);
                if ignore_merge {
                    m.push_str("（未保留原檔的部分屬性）");
                }
                match backup {
                    Backup::None => {}
                    Backup::Kept(p) => m.push_str(&format!("，原檔已備份為 {}", file_name(&p))),
                    Backup::Failed(e) => m.push_str(&format!("。注意：{e}")),
                }
                Ok(m)
            }
            Err(CommitError::MergeFailed(e, w)) => Err(SaveFail { msg: format!("儲存失敗: {e}"), retry: Some(w) }),
            Err(CommitError::Other(e)) if ignore_merge => Err(fail(format!("儲存失敗: {e}（不保留屬性也無法取代原檔，檔案未變更）"))),
            Err(CommitError::Other(e)) => Err(fail(format!("儲存失敗: {e}"))),
        }
    }

    /// 存檔（同步，終端機版使用）；path 為 None 時存回原檔
    pub fn save(&mut self, path: Option<&Path>) -> Result<String, String> {
        let t = Instant::now();
        let path = path.map_or_else(|| self.path.clone(), Path::to_path_buf);
        self.last_edit = EditKind::None;
        match self.buf.save(&path) {
            Ok(()) => {
                self.name = file_name(&path);
                self.path = path;
                Ok(format!("已儲存 ({:.0} ms)", t.elapsed().as_secs_f64() * 1000.0))
            }
            Err(e) => Err(format!("儲存失敗: {e}")),
        }
    }
}

/// 存檔失敗
pub struct SaveFail {
    pub msg: String,
    /// 可能只是無法保留原檔屬性：已寫好的暫存檔，詢問使用者後可用 ignore_merge 重試；
    /// 不重試時要呼叫 `Written::discard`
    pub retry: Option<Written>,
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc_with(name: &str, data: &[u8]) -> Doc {
        let dir = std::env::temp_dir().join(format!("bigedit_doc_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, data).unwrap();
        let mut d = Doc::open(&p).unwrap();
        d.buf.wait_index();
        d
    }

    #[test]
    fn hex_parse_and_format() {
        assert_eq!(parse_hex("4a 6F\n0d0A").unwrap(), vec![0x4A, 0x6F, 0x0D, 0x0A]);
        assert!(parse_hex("ABC").is_err());
        assert!(parse_hex("GG").is_err());
        assert_eq!(to_hex(&[0, 0xFF, 0x10]), "00 FF 10");
    }

    #[test]
    fn overwrite_groups_undo_and_appends() {
        let mut d = doc_with("ow.bin", b"\x00\x01\x02\x03");
        d.raw = true;
        assert!(d.looks_binary());
        d.set_cursor(1, false);
        d.overwrite(&[0xAA], true);
        d.overwrite(&[0xBB], true);
        assert_eq!(d.buf.read(0, 10), b"\x00\xAA\xBB\x03");
        d.set_cursor(4, false);
        d.break_undo_group();
        d.overwrite(&[0xCC, 0xDD], true); // 檔尾附加
        assert_eq!(d.buf.read(0, 10), b"\x00\xAA\xBB\x03\xCC\xDD");
        assert!(d.undo());
        assert_eq!(d.buf.read(0, 10), b"\x00\xAA\xBB\x03");
        assert!(d.undo()); // 連續覆寫是同一個復原點
        assert_eq!(d.buf.read(0, 10), b"\x00\x01\x02\x03");
        // raw 模式下 CRLF 不視為一個字元
        let mut t = doc_with("crlf.txt", b"a\r\nb");
        t.raw = true;
        assert_eq!(t.next_char(1), 2);
    }

    #[test]
    fn find_wraps_without_rescanning() {
        let mut d = doc_with("wrap.txt", b"xx abc yy abc zz");
        d.last_search = "abc".into();
        // 向下：從第二個 abc 之後找，繞回找到第一個
        d.set_cursor(12, false);
        let m = d.find_next(false).unwrap();
        assert_eq!(d.selection(), Some((3, 6)));
        assert!(m.contains("檔頭"));
        // 向上：從第一個 abc 往前找，繞回找到最後一個
        let m = d.find_prev().unwrap();
        assert_eq!(d.selection(), Some((10, 13)));
        assert!(m.contains("檔尾"));
        // 只有一處時，繞回仍能找到它自己
        let mut one = doc_with("one.txt", b"--abc--");
        one.last_search = "abc".into();
        one.set_cursor(0, false);
        one.find_next(true).unwrap();
        assert_eq!(one.selection(), Some((2, 5)));
        one.find_next(false).unwrap();
        assert_eq!(one.selection(), Some((2, 5)));
        one.find_prev().unwrap();
        assert_eq!(one.selection(), Some((2, 5)));
        // 找不到
        one.last_search = "zzz".into();
        assert!(one.find_next(false).is_err());
        assert!(one.find_prev().is_err());
    }

    #[test]
    fn hex_search_and_goto_offset() {
        let mut d = doc_with("s.bin", b"\x00\xFF\xD8\x00\xFF\xD8\x01");
        d.search_hex = true;
        d.last_search = "ff d8".into();
        d.set_cursor(0, false);
        assert!(d.find_next(true).is_ok());
        assert_eq!(d.selection(), Some((1, 3)));
        assert!(d.find_next(false).is_ok());
        assert_eq!(d.selection(), Some((4, 6)));
        assert!(d.find_prev().is_ok());
        assert_eq!(d.selection(), Some((1, 3)));
        d.goto_offset("0x5").unwrap();
        assert_eq!(d.cursor, 5);
        d.goto_offset("3").unwrap();
        assert_eq!(d.cursor, 3);
        d.goto_offset("100%").unwrap();
        assert_eq!(d.cursor, 7);
    }
}
