//! Editor-mode document: the whole text in memory as a rope (ropey).
//! CR, LF and CRLF all break lines (like Notepad++). Decoded from the file's encoding on load, encoded back on save.
//! Used for files below the editor size limit; big files keep the mmap engine (`Doc`).

use crate::compare::encoding::{self, Enc, Unmappable};
use crate::core::doc::{char_width, decode, human, parse_hex, MAX_CLIPBOARD, MAX_LINE_READ};
use crate::core::fsutil::{self, Backup, ReplaceError};
use crate::core::pattern::Pattern;
use crate::core::search::{Dir, Job, Source};
use crate::core::textdoc::TextDoc;
use crate::i18n::tr;
use crate::trf;
use ropey::Rope;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Search window: bytes copied out of the rope per step
const SEARCH_WINDOW: u64 = 1 << 20;
/// Encoding is guessed from this much of the file (whole file only when it turns out not to be UTF-8)
const DETECT_HEAD: usize = 4 << 20;

#[derive(PartialEq, Clone, Copy)]
enum EditKind {
    None,
    Insert,
    Delete,
}

/// One replacement: `del` was removed at `pos` and `ins` put there
struct Edit {
    pos: u64,
    del: String,
    ins: String,
}

/// One undo step
struct Group {
    id: u64,
    edits: Vec<Edit>,
    before: u64,
    after: u64,
}

/// Result of loading a file (built in a background thread)
pub struct Loaded {
    pub rope: Rope,
    pub enc: Enc,
    pub had_errors: bool,
}

/// Read, detect the encoding, decode and build the rope
pub fn load(path: &Path) -> io::Result<Loaded> {
    let bytes = std::fs::read(path)?;
    let enc = detect(&bytes);
    let (text, had_errors) = if enc == Enc::UTF8 {
        match String::from_utf8(bytes) {
            Ok(s) => (s, false),
            Err(e) => {
                let d = encoding::decode(e.as_bytes(), enc);
                (d.text, d.had_errors)
            }
        }
    } else {
        let d = encoding::decode(&bytes, enc);
        (d.text, d.had_errors)
    };
    Ok(Loaded { rope: Rope::from_str(&text), enc, had_errors })
}

/// Guess from the head; check the whole file only if the head looks like UTF-8 but the file is not
fn detect(bytes: &[u8]) -> Enc {
    if bytes.len() <= DETECT_HEAD {
        return encoding::detect(bytes);
    }
    let mut cut = DETECT_HEAD;
    while cut > 0 && bytes[cut] & 0xC0 == 0x80 {
        cut -= 1;
    }
    let e = encoding::detect(&bytes[..cut]);
    if e == Enc::UTF8 && std::str::from_utf8(bytes).is_err() { encoding::detect(bytes) } else { e }
}

/// Bytes [a, b) of a rope (any offsets, not only char boundaries)
fn read_rope(rope: &Rope, a: u64, b: u64) -> Vec<u8> {
    let len = rope.len_bytes() as u64;
    let (a, b) = (a.min(len), b.min(len));
    if a >= b {
        return Vec::new();
    }
    let (chunks, start, _, _) = rope.chunks_at_byte(a as usize);
    let mut out = Vec::with_capacity((b - a) as usize);
    let mut pos = start as u64;
    for c in chunks {
        let bytes = c.as_bytes();
        let lo = a.max(pos) - pos;
        let hi = b.min(pos + bytes.len() as u64) - pos;
        out.extend_from_slice(&bytes[lo as usize..hi as usize]);
        pos += bytes.len() as u64;
        if pos >= b {
            break;
        }
    }
    out
}

/// First match lying entirely within [lo, hi)
fn find_in(rope: &Rope, pat: &Pattern, lo: u64, hi: u64) -> Option<u64> {
    let hi = hi.min(rope.len_bytes() as u64);
    let n = pat.len() as u64;
    if n == 0 {
        return None;
    }
    let mut pos = lo;
    while pos + n <= hi {
        let end = (pos + SEARCH_WINDOW + n - 1).min(hi);
        if let Some(i) = pat.find(&read_rope(rope, pos, end)) {
            return Some(pos + i as u64);
        }
        if end == hi {
            break;
        }
        pos = end + 1 - n;
    }
    None
}

/// Last match lying entirely within [lo, hi)
fn rfind_in(rope: &Rope, pat: &Pattern, lo: u64, hi: u64) -> Option<u64> {
    let n = pat.len() as u64;
    if n == 0 {
        return None;
    }
    let mut end = hi.min(rope.len_bytes() as u64);
    while end >= lo + n {
        let start = end.saturating_sub(SEARCH_WINDOW + n - 1).max(lo);
        if let Some(i) = pat.find_last(&read_rope(rope, start, end)) {
            return Some(start + i as u64);
        }
        if start == lo {
            break;
        }
        end = start + n - 1;
    }
    None
}

/// Immutable copy of an editor document for a background find-all (cloning a rope is O(1))
pub struct RopeText {
    rope: Rope,
    version: u64,
}

impl Source for RopeText {
    fn len(&self) -> u64 {
        self.rope.len_bytes() as u64
    }

    fn version(&self) -> u64 {
        self.version
    }

    fn line_start(&self, off: u64) -> u64 {
        let l = self.rope.byte_to_line(off.min(self.len()) as usize);
        self.rope.line_to_byte(l) as u64
    }

    fn line_end(&self, off: u64) -> u64 {
        let l = self.rope.byte_to_line(off.min(self.len()) as usize);
        if l + 1 < self.rope.len_lines() { self.rope.line_to_byte(l + 1) as u64 - 1 } else { self.len() }
    }

    fn line_of(&self, off: u64) -> Option<u64> {
        Some(self.rope.byte_to_line(off.min(self.len()) as usize) as u64)
    }

    fn find_pat(&self, pat: &Pattern, from: u64, end: u64) -> Option<u64> {
        find_in(&self.rope, pat, from, end)
    }

    fn rfind_pat(&self, pat: &Pattern, lo: u64, end: u64) -> Option<u64> {
        rfind_in(&self.rope, pat, lo, end)
    }
}

/// Outcome of writing the file
pub enum SaveError {
    /// Original attributes may not be keepable: ask, then `retry_replace` with ignore_merge
    Merge(String, PathBuf),
    Other(String),
}

pub struct EdDoc {
    rope: Rope,
    pub path: PathBuf,
    pub name: String,
    cursor: u64,
    anchor: Option<u64>,
    want_col: Option<usize>,
    pub last_search: String,
    pub search_hex: bool,
    pub match_case: bool,
    pub newline: &'static [u8],
    pub enc: Enc,
    /// Undecodable bytes were replaced by U+FFFD on load
    pub had_errors: bool,
    undo: Vec<Group>,
    redo: Vec<Group>,
    last_edit: EditKind,
    last_edit_pos: u64,
    next_group: u64,
    /// Top undo group id at the last save (0 = nothing)
    saved_group: u64,
    version: u64,
    /// Lowest byte offset changed since the last take_changed_from (u64::MAX = none)
    changed_from: u64,
}

impl EdDoc {
    pub fn new(path: &Path, l: Loaded) -> Self {
        let newline = detect_newline(&l.rope);
        let path = path.to_path_buf();
        EdDoc {
            name: path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned()),
            rope: l.rope,
            path,
            cursor: 0,
            anchor: None,
            want_col: None,
            last_search: String::new(),
            search_hex: false,
            match_case: false,
            newline,
            enc: l.enc,
            had_errors: l.had_errors,
            undo: Vec::new(),
            redo: Vec::new(),
            last_edit: EditKind::None,
            last_edit_pos: 0,
            next_group: 0,
            saved_group: 0,
            version: 0,
            changed_from: u64::MAX,
        }
    }

    /// The text (cloning is O(1): background syntax highlighting)
    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    /// Lowest byte offset changed since the last call, if any
    pub fn take_changed_from(&mut self) -> Option<u64> {
        let c = std::mem::replace(&mut self.changed_from, u64::MAX);
        (c != u64::MAX).then_some(c)
    }

    /// Empty untitled document
    pub fn empty(name: String) -> Self {
        let mut d = EdDoc::new(Path::new(""), Loaded { rope: Rope::new(), enc: Enc::UTF8, had_errors: false });
        d.name = name;
        d
    }

    /// Snapshot for a background find-all
    pub fn snapshot(&self) -> RopeText {
        RopeText { rope: self.rope.clone(), version: self.version }
    }

    /// Treat the text as differing from the file until the next save (restored snapshot)
    pub fn mark_unsaved(&mut self) {
        self.saved_group = u64::MAX;
    }

    pub fn is_dirty(&self) -> bool {
        self.undo.last().map_or(0, |g| g.id) != self.saved_group
    }

    pub fn eol_name(&self) -> &'static str {
        match self.newline {
            b"\r\n" => "CRLF",
            b"\r" => "CR",
            _ => "LF",
        }
    }

    /// Put the cursor at a byte offset, moved back to a char boundary
    pub fn place_cursor(&mut self, off: u64) {
        let c = self.char_at(off);
        self.cursor = self.rope.char_to_byte(c) as u64;
        self.anchor = None;
    }

    fn byte(&self, off: u64) -> Option<u8> {
        (off < self.len()).then(|| self.rope.byte(off as usize))
    }

    fn char_at(&self, off: u64) -> usize {
        self.rope.byte_to_char(off.min(self.len()) as usize)
    }

    // ---------- editing primitives ----------

    /// Start (or continue) an undo group
    fn begin(&mut self, kind: EditKind) {
        if self.last_edit != kind || self.cursor != self.last_edit_pos || self.undo.is_empty() {
            self.next_group += 1;
            self.undo.push(Group { id: self.next_group, edits: Vec::new(), before: self.cursor, after: self.cursor });
        }
        self.redo.clear();
        self.last_edit = kind;
    }

    /// Replace [a, b) with ins and record it in the current group
    fn replace(&mut self, a: u64, b: u64, ins: &str) {
        let (ca, cb) = (self.char_at(a), self.char_at(b));
        let del = self.rope.slice(ca..cb).to_string();
        if ca < cb {
            self.rope.remove(ca..cb);
        }
        if !ins.is_empty() {
            self.rope.insert(ca, ins);
        }
        self.version += 1;
        self.changed_from = self.changed_from.min(self.rope.char_to_byte(ca) as u64);
        let g = self.undo.last_mut().expect("begin() before replace()");
        // Typing: extend the previous insert instead of storing one edit per key
        if let Some(l) = g.edits.last_mut() {
            if del.is_empty() && l.del.is_empty() && l.pos + l.ins.len() as u64 == a {
                l.ins.push_str(ins);
                return;
            }
        }
        g.edits.push(Edit { pos: a, del, ins: ins.to_string() });
    }

    /// Record the cursor after the current group's last change
    fn seal(&mut self) {
        if let Some(g) = self.undo.last_mut() {
            g.after = self.cursor;
        }
    }

    fn apply(&mut self, pos: u64, remove_len: usize, ins: &str) {
        let ca = self.char_at(pos);
        let cb = self.char_at(pos + remove_len as u64);
        if ca < cb {
            self.rope.remove(ca..cb);
        }
        if !ins.is_empty() {
            self.rope.insert(ca, ins);
        }
        self.version += 1;
        self.changed_from = self.changed_from.min(self.rope.char_to_byte(ca) as u64);
    }

    // ---------- search helpers ----------

    fn find_dir(&mut self, forward: bool, include_cursor: bool) -> Result<String, String> {
        if self.last_search.trim().is_empty() {
            return Err(tr("請先輸入搜尋字串").into());
        }
        let needle = self.search_pattern()?;
        let t = Instant::now();
        let base = self.selection().map_or(self.cursor, |(s, _)| s);
        let n = needle.len() as u64;
        // Same passes as the big-file engine: a miss scans the text once
        let (hit, wrapped) = if forward {
            let from = if include_cursor { base } else { base + 1 };
            match find_in(&self.rope, &needle, from, u64::MAX) {
                Some(p) => (Some(p), false),
                None => (find_in(&self.rope, &needle, 0, from + n - 1), true),
            }
        } else {
            match rfind_in(&self.rope, &needle, 0, base + n - 1) {
                Some(p) => (Some(p), false),
                None => (rfind_in(&self.rope, &needle, base, self.len()), true),
            }
        };
        match hit {
            Some(p) => {
                self.anchor = Some(p);
                self.cursor = p + n;
                self.want_col = None;
                Ok(trf!(
                    "找到 \"{text}\"{wrap} ({ms} ms)",
                    text = self.last_search,
                    wrap = match (wrapped, forward) {
                        (false, _) => "",
                        (true, true) => tr(" (已從檔頭繼續)"),
                        (true, false) => tr(" (已從檔尾繼續)"),
                    },
                    ms = format!("{:.1}", t.elapsed().as_secs_f64() * 1000.0)
                ))
            }
            None => Err(trf!("找不到 \"{last_search}\"", last_search = self.last_search)),
        }
    }

    // ---------- save ----------

    /// Encode the whole text in the document's encoding (UTF-8 is written straight from the rope instead)
    pub fn encode(&self, enc: Enc) -> Result<Vec<u8>, Unmappable> {
        encoding::encode(&self.rope.to_string(), enc)
    }

    /// Write to path through a tmp file and replace the original (keeping its attributes).
    /// `bytes` None writes UTF-8 (with BOM if `enc` has one) directly from the rope.
    pub fn write(&mut self, path: &Path, enc: Enc, bytes: Option<Vec<u8>>, keep_bak: bool) -> Result<Backup, SaveError> {
        let tmp = crate::core::buffer::tmp_path(path);
        let written = (|| -> io::Result<()> {
            let f = std::fs::File::create(&tmp)?;
            let mut w = io::BufWriter::with_capacity(1 << 20, &f);
            match &bytes {
                Some(b) => w.write_all(b)?,
                None => {
                    if enc.bom {
                        w.write_all(b"\xEF\xBB\xBF")?;
                    }
                    for c in self.rope.chunks() {
                        w.write_all(c.as_bytes())?;
                    }
                }
            }
            w.flush()?;
            drop(w);
            f.sync_all()
        })();
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(SaveError::Other(trf!("儲存失敗: {e}", e = e)));
        }
        self.replace_with(path, &tmp, enc, false, keep_bak)
    }

    /// Second attempt after the user accepted losing the original's attributes
    pub fn retry_replace(&mut self, path: &Path, tmp: &Path, keep_bak: bool) -> Result<Backup, SaveError> {
        self.replace_with(path, tmp, self.enc, true, keep_bak)
    }

    /// Give up after a merge failure: delete the tmp file
    pub fn discard_tmp(tmp: &Path) {
        let _ = std::fs::remove_file(tmp);
    }

    fn replace_with(&mut self, path: &Path, tmp: &Path, enc: Enc, ignore_merge: bool, keep_bak: bool) -> Result<Backup, SaveError> {
        match fsutil::replace(path, tmp, ignore_merge, keep_bak) {
            Ok(b) => {
                self.saved_at(path, enc);
                Ok(b)
            }
            Err(ReplaceError::Failed(e)) if !ignore_merge && fsutil::may_be_merge_error(&e) => {
                Err(SaveError::Merge(e.to_string(), tmp.to_path_buf()))
            }
            Err(ReplaceError::Failed(e)) => {
                let _ = std::fs::remove_file(tmp);
                Err(SaveError::Other(trf!("儲存失敗: {e}", e = e)))
            }
            // Both files are kept; the message says where
            Err(ReplaceError::Stranded(e)) => Err(SaveError::Other(trf!("儲存失敗: {e}", e = e))),
        }
    }

    fn saved_at(&mut self, path: &Path, enc: Enc) {
        self.saved_group = self.undo.last().map_or(0, |g| g.id);
        self.last_edit = EditKind::None;
        self.enc = enc;
        self.had_errors = false;
        self.path = path.to_path_buf();
        self.name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    }
}

/// First line break in the first 64 KB; none: the platform default
fn detect_newline(r: &Rope) -> &'static [u8] {
    let mut prev_cr = false;
    let mut seen = 0;
    for c in r.chunks() {
        for &b in c.as_bytes() {
            match (prev_cr, b) {
                (true, b'\n') => return b"\r\n",
                (true, _) => return b"\r",
                (false, b'\n') => return b"\n",
                (false, b'\r') => prev_cr = true,
                _ => {}
            }
        }
        seen += c.len();
        if seen >= 1 << 16 {
            break;
        }
    }
    match prev_cr {
        true => b"\r",
        false if cfg!(windows) => b"\r\n",
        false => b"\n",
    }
}

impl TextDoc for EdDoc {
    fn len(&self) -> u64 {
        self.rope.len_bytes() as u64
    }

    fn line_count(&self) -> Option<u64> {
        Some(self.rope.len_lines() as u64)
    }

    fn line_of(&self, off: u64) -> Option<u64> {
        Some(self.rope.byte_to_line(off.min(self.len()) as usize) as u64)
    }

    fn offset_of_line(&self, line: u64) -> Option<u64> {
        let line = line.min(self.rope.len_lines() as u64 - 1);
        Some(self.rope.line_to_byte(line as usize) as u64)
    }

    fn line_start(&self, off: u64) -> u64 {
        let l = self.rope.byte_to_line(off.min(self.len()) as usize);
        self.rope.line_to_byte(l) as u64
    }

    fn line_end(&self, off: u64) -> u64 {
        let l = self.rope.byte_to_line(off.min(self.len()) as usize);
        if l + 1 >= self.rope.len_lines() {
            return self.len();
        }
        let e = self.rope.line_to_byte(l + 1) as u64;
        if e >= 2 && self.byte(e - 2) == Some(b'\r') && self.byte(e - 1) == Some(b'\n') { e - 2 } else { e - 1 }
    }

    fn next_line(&self, off: u64) -> Option<u64> {
        let l = self.rope.byte_to_line(off.min(self.len()) as usize);
        (l + 1 < self.rope.len_lines()).then(|| self.rope.line_to_byte(l + 1) as u64)
    }

    fn move_lines(&self, ls: u64, n: i64) -> u64 {
        let l = self.rope.byte_to_line(ls.min(self.len()) as usize) as i64;
        let t = (l + n).clamp(0, self.rope.len_lines() as i64 - 1);
        self.rope.line_to_byte(t as usize) as u64
    }

    fn col_of(&self, ls: u64, off: u64) -> usize {
        let bytes = self.read(ls.max(off.saturating_sub(MAX_LINE_READ)), off);
        let (mut col, mut i) = (0, 0);
        while i < bytes.len() {
            let (c, l) = decode(&bytes, i);
            col += char_width(c, col);
            i += l;
        }
        col
    }

    fn offset_at_col(&self, ls: u64, want: usize) -> u64 {
        let le = self.line_end(ls);
        let bytes = self.read(ls, le.min(ls + ((want as u64 + 1) * 16).min(MAX_LINE_READ)));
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

    fn prev_char(&self, off: u64) -> u64 {
        if off == 0 {
            return 0;
        }
        let off = off.min(self.len());
        if off >= 2 && self.byte(off - 1) == Some(b'\n') && self.byte(off - 2) == Some(b'\r') {
            return off - 2;
        }
        let c = self.char_at(off);
        self.rope.char_to_byte(c.saturating_sub(1)) as u64
    }

    fn next_char(&self, off: u64) -> u64 {
        if off >= self.len() {
            return self.len();
        }
        if self.byte(off) == Some(b'\r') && self.byte(off + 1) == Some(b'\n') {
            return off + 2;
        }
        self.rope.char_to_byte(self.char_at(off) + 1) as u64
    }

    fn read(&self, a: u64, b: u64) -> Vec<u8> {
        read_rope(&self.rope, a, b)
    }

    fn cursor(&self) -> u64 {
        self.cursor
    }

    fn anchor(&self) -> Option<u64> {
        self.anchor
    }

    fn set_sel(&mut self, anchor: Option<u64>, cursor: u64) {
        self.anchor = anchor;
        self.cursor = cursor;
    }

    fn set_want_col(&mut self, c: Option<usize>) {
        self.want_col = c;
    }

    fn set_cursor(&mut self, pos: u64, extend: bool) {
        let pos = pos.min(self.len());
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

    fn selection(&self) -> Option<(u64, u64)> {
        let a = self.anchor?;
        let (s, e) = if a < self.cursor { (a, self.cursor) } else { (self.cursor, a) };
        (s < e).then_some((s, e))
    }

    fn select_all(&mut self) {
        self.anchor = Some(0);
        self.cursor = self.len();
    }

    fn move_vert(&mut self, n: i64, extend: bool) {
        let cls = self.line_start(self.cursor);
        let want = self.want_col.unwrap_or_else(|| self.col_of(cls, self.cursor));
        let target = self.move_lines(cls, n);
        let pos = self.offset_at_col(target, want);
        self.set_cursor(pos, extend);
        self.want_col = Some(want);
    }

    fn selected_text(&self) -> Option<Result<String, String>> {
        let (s, e) = self.selection()?;
        if e - s > MAX_CLIPBOARD {
            return Some(Err(trf!("選取範圍 {v1} 太大，上限 {v2}", v1 = human(e - s), v2 = human(MAX_CLIPBOARD))));
        }
        Some(Ok(self.rope.slice(self.char_at(s)..self.char_at(e)).to_string()))
    }

    fn selected_bytes(&self, limit: u64) -> Option<Result<Vec<u8>, String>> {
        let (s, e) = self.selection()?;
        if e - s > limit {
            return Some(Err(trf!("選取範圍 {v1} 太大，上限 {v2}", v1 = human(e - s), v2 = human(limit))));
        }
        Some(Ok(self.read(s, e)))
    }

    fn newline(&self) -> &'static [u8] {
        self.newline
    }

    fn insert(&mut self, text: &[u8]) {
        if self.delete_selection() {
            // Same undo step as deleting the selection
            self.last_edit = EditKind::Insert;
            self.last_edit_pos = self.cursor;
        }
        if text.is_empty() {
            return;
        }
        let s = String::from_utf8_lossy(text);
        self.begin(EditKind::Insert);
        self.replace(self.cursor, self.cursor, &s);
        self.cursor += s.len() as u64;
        self.last_edit_pos = self.cursor;
        self.seal();
    }

    fn insert_newline(&mut self) {
        let nl = self.newline;
        self.insert(nl);
        self.last_edit = EditKind::None;
    }

    fn backspace(&mut self) {
        if self.delete_selection() || self.cursor == 0 {
            return;
        }
        let p = self.prev_char(self.cursor);
        self.begin(EditKind::Delete);
        self.replace(p, self.cursor, "");
        self.cursor = p;
        self.last_edit_pos = p;
        self.seal();
    }

    fn delete_forward(&mut self) {
        if self.delete_selection() {
            return;
        }
        let e = self.next_char(self.cursor);
        if e > self.cursor {
            self.begin(EditKind::Delete);
            self.replace(self.cursor, e, "");
            self.last_edit_pos = self.cursor;
            self.seal();
        }
    }

    fn delete_selection(&mut self) -> bool {
        let Some((s, e)) = self.selection() else {
            self.anchor = None;
            return false;
        };
        self.last_edit = EditKind::None;
        self.begin(EditKind::Delete);
        self.replace(s, e, "");
        self.cursor = s;
        self.anchor = None;
        self.last_edit = EditKind::None;
        self.seal();
        true
    }

    fn undo(&mut self) -> bool {
        let Some(g) = self.undo.pop() else { return false };
        for e in g.edits.iter().rev() {
            self.apply(e.pos, e.ins.len(), &e.del);
        }
        self.cursor = g.before.min(self.len());
        self.anchor = None;
        self.last_edit = EditKind::None;
        self.redo.push(g);
        true
    }

    fn redo(&mut self) -> bool {
        let Some(g) = self.redo.pop() else { return false };
        for e in &g.edits {
            self.apply(e.pos, e.del.len(), &e.ins);
        }
        self.cursor = g.after.min(self.len());
        self.anchor = None;
        self.last_edit = EditKind::None;
        self.undo.push(g);
        true
    }

    fn break_undo_group(&mut self) {
        self.last_edit = EditKind::None;
    }

    fn last_search(&self) -> &str {
        &self.last_search
    }

    fn set_last_search(&mut self, s: String) {
        self.last_search = s;
    }

    fn search_hex(&self) -> bool {
        self.search_hex
    }

    fn search_hex_mut(&mut self) -> &mut bool {
        &mut self.search_hex
    }

    fn match_case(&self) -> bool {
        self.match_case
    }

    fn match_case_mut(&mut self) -> &mut bool {
        &mut self.match_case
    }

    fn search_pattern(&self) -> Result<Pattern, String> {
        if self.search_hex {
            Ok(Pattern::exact(&parse_hex(&self.last_search)?))
        } else {
            Ok(Pattern::new(self.last_search.as_bytes(), self.match_case))
        }
    }

    fn find_next(&mut self, include_cursor: bool) -> Result<String, String> {
        self.find_dir(true, include_cursor)
    }

    fn find_prev(&mut self) -> Result<String, String> {
        self.find_dir(false, false)
    }

    fn goto(&mut self, input: &str) -> Result<(), String> {
        let s = input.trim();
        let target = if let Some(p) = s.strip_suffix('%') {
            let v: f64 = p.trim().parse().map_err(|_| tr("格式錯誤").to_string())?;
            let off = (self.len() as f64 * v.clamp(0.0, 100.0) / 100.0) as u64;
            self.line_start(off)
        } else {
            let n: u64 = s.parse().map_err(|_| tr("格式錯誤").to_string())?;
            self.offset_of_line(n.saturating_sub(1)).unwrap_or(0)
        };
        self.set_cursor(target, false);
        self.want_col = None;
        Ok(())
    }

    fn version(&self) -> u64 {
        self.version
    }

    fn spawn_search(&self, pat: Pattern, start: u64, dir: Dir, lines: usize) -> Job {
        Job::spawn(self.snapshot(), pat, start, dir, lines)
    }

    fn goto_offset(&mut self, input: &str) -> Result<(), String> {
        let s = input.trim();
        let len = self.len();
        let target = if let Some(p) = s.strip_suffix('%') {
            let v: f64 = p.trim().parse().map_err(|_| tr("格式錯誤").to_string())?;
            (len as f64 * v.clamp(0.0, 100.0) / 100.0) as u64
        } else if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            u64::from_str_radix(h.trim(), 16).map_err(|_| tr("格式錯誤").to_string())?
        } else {
            s.parse().map_err(|_| tr("格式錯誤").to_string())?
        };
        // Keep the cursor on a char boundary
        let c = self.char_at(target.min(len));
        self.set_cursor(self.rope.char_to_byte(c) as u64, false);
        self.want_col = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(text: &str) -> EdDoc {
        EdDoc::new(Path::new("t.txt"), Loaded { rope: Rope::from_str(text), enc: Enc::UTF8, had_errors: false })
    }

    #[test]
    fn cr_lf_crlf_all_break_lines() {
        let d = doc("a\rb\nc\r\nd");
        assert_eq!(d.line_count(), Some(4));
        assert_eq!(d.line_end(0), 1);
        assert_eq!(d.next_line(0), Some(2));
        assert_eq!(d.line_end(4), 5);
        assert_eq!(d.next_line(4), Some(7));
        assert_eq!(d.line_of(7), Some(3));
        assert_eq!(d.next_line(7), None);
        // CRLF is one step for the cursor
        assert_eq!(d.next_char(5), 7);
        assert_eq!(d.prev_char(7), 5);
        assert_eq!(d.eol_name(), "CR");
        assert_eq!(d.offset_of_line(99), Some(7));
    }

    #[test]
    fn typing_groups_and_undo_redo_restore() {
        let mut d = doc("中文\n");
        d.set_cursor(3, false);
        for c in ["x", "y", "z"] {
            d.insert(c.as_bytes());
        }
        assert_eq!(d.read(0, 99), "中xyz文\n".as_bytes());
        assert!(d.is_dirty());
        d.backspace();
        d.backspace();
        assert_eq!(d.read(0, 99), "中x文\n".as_bytes());
        assert!(d.undo()); // both backspaces
        assert_eq!(d.read(0, 99), "中xyz文\n".as_bytes());
        assert!(d.undo()); // all typing
        assert_eq!(d.read(0, 99), "中文\n".as_bytes());
        assert!(!d.is_dirty());
        assert!(d.redo());
        assert_eq!(d.cursor(), 6);
        // Selection replaced by typing is one undo step
        d.set_sel(Some(0), 3);
        d.insert(b"A");
        assert_eq!(d.read(0, 99), "Axyz文\n".as_bytes());
        d.undo();
        assert_eq!(d.read(0, 99), "中xyz文\n".as_bytes());
    }

    #[test]
    fn find_wraps_and_read_crosses_chunks() {
        let big = "abc ".repeat(100_000) + "KEY" + &" def".repeat(100_000);
        let mut d = doc(&big);
        assert_eq!(d.read(0, d.len()), big.as_bytes());
        d.last_search = "key".into();
        d.find_next(true).unwrap();
        assert_eq!(d.selection(), Some((400_000, 400_003)));
        d.set_cursor(d.len(), false);
        let m = d.find_next(false).unwrap();
        assert!(m.contains("檔頭"));
        d.match_case = true;
        assert!(d.find_prev().is_err());
    }

    #[test]
    fn find_all_on_rope_snapshot_uses_editor_lines() {
        use crate::core::search::{search, Ctl, Dir};
        let d = doc("a KEY\rb\r\nKEY c KEY\nz");
        let b = search(&d.snapshot(), &Pattern::exact(b"KEY"), 0, Dir::After, 10, &Ctl::default());
        let got: Vec<_> = b.hits.iter().map(|h| (h.line_start, h.line_end, h.line_no, h.first, h.count)).collect();
        assert_eq!(got, vec![(0, 5, Some(0), 2, 1), (9, 18, Some(2), 9, 2)]);
        // Backward from the last line finds the same lines
        let b = search(&d.snapshot(), &Pattern::exact(b"KEY"), d.len(), Dir::Before, 10, &Ctl::default());
        assert_eq!(b.hits.iter().map(|h| h.line_no).collect::<Vec<_>>(), vec![Some(0), Some(2)]);
        assert_eq!(b.version, d.version());
    }

    #[test]
    fn saves_in_original_encoding() {        let dir = std::env::temp_dir().join(format!("bigedit_rope_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("big5.txt");
        let big5 = Enc { encoding: encoding_rs::BIG5, bom: false };
        std::fs::write(&p, encoding::encode("中文\r\n".repeat(200).as_str(), big5).unwrap()).unwrap();
        let mut d = EdDoc::new(&p, load(&p).unwrap());
        assert_eq!(d.enc, big5);
        assert_eq!(d.newline, b"\r\n");
        d.set_cursor(0, false);
        d.insert("一".as_bytes());
        let bytes = d.encode(d.enc).unwrap();
        assert!(d.write(&p, d.enc, Some(bytes), false).is_ok());
        assert!(!d.is_dirty());
        let back = std::fs::read(&p).unwrap();
        assert_eq!(back, encoding::encode(&format!("一{}", "中文\r\n".repeat(200)), big5).unwrap());
        // UTF-8 straight from the rope
        let q = dir.join("u8.txt");
        assert!(d.write(&q, Enc::UTF8, None, false).is_ok());
        assert_eq!(std::fs::read_to_string(&q).unwrap(), format!("一{}", "中文\r\n".repeat(200)));
    }
}
