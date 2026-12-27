//! Large-file text buffer: mmap + piece table + chunked line index.
//!
//! - The original file is mapped read-only: O(1) open, no data copied.
//!   Small files (compare mode) are held entirely in memory (`Buffer::from_bytes`), file not locked.
//! - All edits go to the append-only `add` buffer; the piece list describes the current content.
//! - A background thread counts newlines per 1 MiB chunk with SIMD in parallel (prefix sum),
//!   so line <-> offset conversion scans at most one chunk.

use crate::core::pattern::Pattern;
use crate::i18n::tr;
use crate::trf;
use memchr::{memchr, memchr_iter, memrchr};
use memmap2::Mmap;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;

pub const CHUNK: usize = 1 << 20;
const UNKNOWN: u64 = u64::MAX;
const MAX_UNDO: usize = 2000;
/// Start / max block size for reverse search
const RFIND_MIN_BLOCK: u64 = 64 << 10;
const RFIND_MAX_BLOCK: u64 = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Src {
    Orig,
    Add,
}

#[derive(Clone, Copy, Debug)]
struct Piece {
    src: Src,
    start: u64,
    len: u64,
    /// Newlines in this piece; UNKNOWN until the original-file index is ready.
    nl: u64,
}

struct LineIndex {
    /// prefix[i] = total newlines in chunks 0..i of the original file
    prefix: Vec<u64>,
}

/// Undo point
struct UndoPoint {
    pieces: Vec<Piece>,
    cursor: u64,
}

/// Size of each add-buffer segment (tiny in tests so cross-segment cases get exercised)
#[cfg(not(test))]
const ADD_SEG: usize = 4 << 20;
#[cfg(test)]
const ADD_SEG: usize = 4096;

/// Append-only storage for edits, in segments.
///
/// Snapshots copy only the segment Arcs. If the last segment is shared by a snapshot (Arc::get_mut fails),
/// new content goes to a new segment, so snapshots and editing alongside them never copy data.
/// One append always lands in one segment, so no piece spans segments.
#[derive(Clone, Default)]
struct AddStore {
    segs: Vec<Arc<Vec<u8>>>,
    /// bases[i] = global offset of the first byte of segment i
    bases: Vec<u64>,
    len: u64,
}

impl AddStore {
    /// Append text; returns (start, whether a new segment was opened)
    fn append(&mut self, text: &[u8]) -> (u64, bool) {
        let start = self.len;
        let mut new_seg = true;
        if let Some(v) = self.segs.last_mut().and_then(Arc::get_mut) {
            if v.len() + text.len() <= ADD_SEG {
                v.extend_from_slice(text);
                new_seg = false;
            }
        }
        if new_seg {
            let mut v = Vec::with_capacity(ADD_SEG.max(text.len()));
            v.extend_from_slice(text);
            self.segs.push(Arc::new(v));
            self.bases.push(start);
        }
        self.len += text.len() as u64;
        (start, new_seg)
    }

    fn get(&self, start: u64, len: u64) -> &[u8] {
        let i = self.bases.partition_point(|&b| b <= start) - 1;
        let s = (start - self.bases[i]) as usize;
        &self.segs[i][s..s + len as usize]
    }
}

/// Original content: read-only mmap for large files; small files (compare mode) in memory, file not locked
enum Orig {
    Map(Mmap),
    Mem(Vec<u8>),
}

impl std::ops::Deref for Orig {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Orig::Map(m) => m,
            Orig::Mem(v) => v,
        }
    }
}

/// Read-only view of the content, also the snapshot type: cheap to clone (piece list and Arcs only),
/// can be handed to a background thread for search or save while the main thread keeps editing.
#[derive(Clone)]
pub struct Text {
    orig: Option<Arc<Orig>>,
    add: AddStore,
    pieces: Vec<Piece>,
    /// starts[i] = logical start of piece i; last element = total length
    starts: Vec<u64>,
    /// nl_starts[i] = newlines before piece i (valid only when lines_ready)
    nl_starts: Vec<u64>,
    lines_ready: bool,
    index: Arc<OnceLock<LineIndex>>,
    /// Content version: +1 on every change (including undo / redo), used to detect stale search results
    version: u64,
}

/// Editable buffer: Text plus index thread, undo history, etc.
/// Deref gives access to all read-only Text methods.
pub struct Buffer {
    text: Text,
    progress: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    indexer: Option<JoinHandle<()>>,
    undo: Vec<UndoPoint>,
    redo: Vec<UndoPoint>,
    dirty: bool,
    /// Currently mapped file (remapped from here when a save fails)
    file: PathBuf,
}

impl std::ops::Deref for Buffer {
    type Target = Text;
    fn deref(&self) -> &Text {
        &self.text
    }
}

impl std::ops::DerefMut for Buffer {
    fn deref_mut(&mut self) -> &mut Text {
        &mut self.text
    }
}

#[inline]
fn cnt(d: &[u8]) -> u64 {
    bytecount::count(d, b'\n') as u64
}

fn map_file(path: &Path) -> io::Result<Option<Arc<Orig>>> {
    match File::open(path) {
        Ok(f) => {
            if f.metadata()?.len() == 0 {
                Ok(None)
            } else {
                // SAFETY: read-only mapping; content may change if another program truncates/modifies the file.
                Ok(Some(Arc::new(Orig::Map(unsafe { Mmap::map(&f)? }))))
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn build_index(m: &[u8], out: &OnceLock<LineIndex>, prog: &AtomicU64, cancel: &AtomicBool) {
    let data: &[u8] = &m[..];
    let n = data.len().div_ceil(CHUNK);
    let threads = std::thread::available_parallelism()
        .map_or(4, |t| t.get())
        .clamp(1, 16)
        .min(n.max(1));
    let per = n.div_ceil(threads);
    let parts: Vec<Vec<u64>> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads)
            .map(|t| {
                s.spawn(move || {
                    let (a, b) = ((t * per).min(n), ((t + 1) * per).min(n));
                    let mut v = Vec::with_capacity(b - a);
                    for ci in a..b {
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let c = &data[ci * CHUNK..((ci + 1) * CHUNK).min(data.len())];
                        v.push(cnt(c));
                        prog.fetch_add(c.len() as u64, Ordering::Relaxed);
                    }
                    v
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    let mut prefix = Vec::with_capacity(n + 1);
    prefix.push(0);
    let mut acc = 0;
    for c in parts.into_iter().flatten() {
        acc += c;
        prefix.push(acc);
    }
    let _ = out.set(LineIndex { prefix });
}

/// When a save fails and the original is unreadable, write a recovery file with the current content (same folder, never overwrites)
fn recover_path(path: &Path) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    (0..)
        .map(|i| path.with_file_name(format!("{name}.bigedit-recover{}", if i == 0 { String::new() } else { i.to_string() })))
        .find(|p| fs::symlink_metadata(p).is_err())
        .unwrap()
}

fn is_recover_file(p: &Path) -> bool {
    p.file_name().is_some_and(|n| n.to_string_lossy().contains(".bigedit-recover"))
}

/// Tmp file path for saving (same folder as the target)
pub fn tmp_path(path: &Path) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!(".{name}.bigedit-tmp"))
}

impl Buffer {
    pub fn open(path: &Path) -> io::Result<Self> {
        Ok(Self::with_orig(map_file(path)?, path))
    }

    /// Content held entirely in memory (compare mode: file not locked). path only records the name and is not read
    pub fn from_bytes(path: &Path, bytes: Vec<u8>) -> Self {
        let orig = (!bytes.is_empty()).then(|| Arc::new(Orig::Mem(bytes)));
        Self::with_orig(orig, path)
    }

    /// Content is in memory (`from_bytes`) rather than a mapped file
    pub fn in_memory(&self) -> bool {
        matches!(self.orig.as_deref(), Some(Orig::Mem(_)))
    }

    /// Mark as saved after the caller wrote the file itself (e.g. in the original encoding)
    pub fn mark_saved(&mut self) {
        self.dirty = false;
    }

    fn with_orig(orig: Option<Arc<Orig>>, path: &Path) -> Self {
        let mut b = Buffer {
            text: Text {
                orig,
                add: AddStore::default(),
                pieces: Vec::new(),
                starts: vec![0],
                nl_starts: vec![0],
                lines_ready: false,
                index: Arc::new(OnceLock::new()),
                version: 0,
            },
            progress: Arc::new(AtomicU64::new(0)),
            cancel: Arc::new(AtomicBool::new(false)),
            indexer: None,
            undo: Vec::new(),
            redo: Vec::new(),
            dirty: false,
            file: path.to_path_buf(),
        };
        if let Some(m) = &b.text.orig {
            b.text.pieces.push(Piece { src: Src::Orig, start: 0, len: m.len() as u64, nl: UNKNOWN });
        }
        b.start_indexer();
        b.rebuild();
        b
    }

    fn start_indexer(&mut self) {
        self.index = Arc::new(OnceLock::new());
        self.progress = Arc::new(AtomicU64::new(0));
        self.cancel = Arc::new(AtomicBool::new(false));
        match &self.orig {
            Some(m) => {
                let (m, idx, prog, cancel) =
                    (m.clone(), self.index.clone(), self.progress.clone(), self.cancel.clone());
                self.indexer = Some(std::thread::spawn(move || build_index(&m, &idx, &prog, &cancel)));
            }
            None => {
                let _ = self.index.set(LineIndex { prefix: vec![0] });
            }
        }
    }

    fn stop_indexer(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(h) = self.indexer.take() {
            let _ = h.join();
        }
    }

    /// Block until the background index is done.
    pub fn wait_index(&mut self) {
        if let Some(h) = self.indexer.take() {
            let _ = h.join();
        }
        self.refresh_lines();
    }

    /// Index progress 0..1; None when done.
    pub fn index_progress(&self) -> Option<f64> {
        if self.index.get().is_some() {
            return None;
        }
        let total = self.orig.as_ref().map_or(1, |m| m.len().max(1)) as f64;
        Some(self.progress.load(Ordering::Relaxed) as f64 / total)
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Snapshot of the current content: later edits do not affect it; can be sent to other threads
    pub fn snapshot(&self) -> Text {
        self.text.clone()
    }

    pub fn insert(&mut self, pos: u64, text: &[u8]) {
        if text.is_empty() {
            return;
        }
        let t = &mut self.text;
        let pos = pos.min(t.len());
        let (add_start, new_seg) = t.add.append(text);
        let np = Piece { src: Src::Add, start: add_start, len: text.len() as u64, nl: cnt(text) };
        let (i, rel) = if pos == t.len() { (t.pieces.len(), 0) } else { t.locate(pos) };
        if rel == 0 {
            // Continuous typing: extend the previous add piece to avoid piece bloat (must not cross add segments)
            if i > 0 && !new_seg {
                let prev = &mut t.pieces[i - 1];
                if prev.src == Src::Add && prev.start + prev.len == add_start {
                    prev.len += np.len;
                    prev.nl += np.nl;
                    self.after_edit();
                    return;
                }
            }
            t.pieces.insert(i, np);
        } else {
            let p = t.pieces[i];
            let l = t.sub(&p, 0, rel);
            let r = t.sub(&p, rel, p.len);
            t.pieces.splice(i..=i, [l, np, r]);
        }
        self.after_edit();
    }

    pub fn delete(&mut self, a: u64, b: u64) {
        let t = &mut self.text;
        let b = b.min(t.len());
        if a >= b {
            return;
        }
        let (i, ra) = t.locate(a);
        let (j, rb) = t.locate(b - 1);
        let rb = rb + 1;
        let mut repl = Vec::with_capacity(2);
        if ra > 0 {
            let p = t.pieces[i];
            repl.push(t.sub(&p, 0, ra));
        }
        let pj = t.pieces[j];
        if rb < pj.len {
            repl.push(t.sub(&pj, rb, pj.len));
        }
        t.pieces.splice(i..=j, repl);
        self.after_edit();
    }

    fn after_edit(&mut self) {
        self.dirty = true;
        self.text.version += 1;
        self.text.rebuild();
    }

    /// Call before a group of edits to record an undo point.
    pub fn checkpoint(&mut self, cursor: u64) {
        self.undo.push(UndoPoint { pieces: self.text.pieces.clone(), cursor });
        if self.undo.len() > MAX_UNDO {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub fn undo(&mut self, cursor: u64) -> Option<u64> {
        let s = self.undo.pop()?;
        let cur = std::mem::replace(&mut self.text.pieces, s.pieces);
        self.redo.push(UndoPoint { pieces: cur, cursor });
        self.after_edit();
        Some(s.cursor)
    }

    pub fn redo(&mut self, cursor: u64) -> Option<u64> {
        let s = self.redo.pop()?;
        let cur = std::mem::replace(&mut self.text.pieces, s.pieces);
        self.undo.push(UndoPoint { pieces: cur, cursor });
        self.after_edit();
        Some(s.cursor)
    }
}

impl Text {
    pub fn len(&self) -> u64 {
        *self.starts.last().unwrap()
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    fn orig_data(&self) -> &[u8] {
        self.orig.as_deref().map_or(&[], |m| &m[..])
    }

    fn slice(&self, p: &Piece) -> &[u8] {
        match p.src {
            Src::Orig => &self.orig_data()[p.start as usize..(p.start + p.len) as usize],
            Src::Add => self.add.get(p.start, p.len),
        }
    }

    fn count_nl(&self, src: Src, a: u64, b: u64) -> Option<u64> {
        match src {
            Src::Add => Some(cnt(self.add.get(a, b - a))),
            Src::Orig => {
                let (a, b) = (a as usize, b as usize);
                let idx = self.index.get()?;
                let d = self.orig_data();
                let (ca, cb) = (a.div_ceil(CHUNK), b / CHUNK);
                if ca >= cb {
                    return Some(cnt(&d[a..b]));
                }
                Some(cnt(&d[a..ca * CHUNK]) + idx.prefix[cb] - idx.prefix[ca] + cnt(&d[cb * CHUNK..b]))
            }
        }
    }

    /// Position of the k-th (k>=1) newline in src[s..e) (absolute offset in src).
    fn nth_nl(&self, src: Src, s: u64, e: u64, k: u64) -> u64 {
        let scan = |d: &[u8], a: usize, b: usize, k: u64| -> u64 {
            (a + memchr_iter(b'\n', &d[a..b]).nth((k - 1) as usize).expect("newline")) as u64
        };
        if src == Src::Add {
            let d = self.add.get(s, e - s);
            return s + scan(d, 0, d.len(), k);
        }
        // Original file: scan the incomplete leading chunk, then jump to the target chunk via prefix sum
        let (s, e) = (s as usize, e as usize);
        let d = self.orig_data();
        let idx = self.index.get().expect("index");
        let head_end = (s.div_ceil(CHUNK) * CHUNK).min(e);
        let c = cnt(&d[s..head_end]);
        if c >= k {
            return scan(d, s, head_end, k);
        }
        let k = k - c;
        let (first, last) = (head_end / CHUNK, e / CHUNK);
        let base = idx.prefix[first];
        let x = idx.prefix[first..=last].partition_point(|&v| v - base < k);
        if x <= last - first {
            let ch = first + x - 1;
            return scan(d, ch * CHUNK, (ch + 1) * CHUNK, k - (idx.prefix[ch] - base));
        }
        scan(d, last * CHUNK, e, k - (idx.prefix[last] - base))
    }

    fn rebuild(&mut self) {
        self.starts.clear();
        self.starts.push(0);
        let mut acc = 0;
        for p in &self.pieces {
            acc += p.len;
            self.starts.push(acc);
        }
        self.lines_ready = false;
        self.refresh_lines();
    }

    /// Fill in piece newline counts once the index is done. Call before each frame; O(1) when ready.
    pub fn refresh_lines(&mut self) -> bool {
        if self.lines_ready {
            return true;
        }
        if self.index.get().is_none() {
            return false;
        }
        for i in 0..self.pieces.len() {
            let p = self.pieces[i];
            if p.nl == UNKNOWN {
                self.pieces[i].nl = self.count_nl(p.src, p.start, p.start + p.len).unwrap();
            }
        }
        self.nl_starts.clear();
        self.nl_starts.push(0);
        let mut acc = 0;
        for p in &self.pieces {
            acc += p.nl;
            self.nl_starts.push(acc);
        }
        self.lines_ready = true;
        true
    }

    fn locate(&self, pos: u64) -> (usize, u64) {
        let i = self.starts.partition_point(|&s| s <= pos) - 1;
        (i, pos - self.starts[i])
    }

    pub fn chunks_from(&self, off: u64) -> impl Iterator<Item = &[u8]> + '_ {
        let (i, rel) = if off >= self.len() { (self.pieces.len(), 0) } else { self.locate(off) };
        self.pieces[i..].iter().enumerate().map(move |(k, p)| {
            let s = self.slice(p);
            if k == 0 { &s[rel as usize..] } else { s }
        })
    }

    pub fn chunks_before(&self, off: u64) -> impl Iterator<Item = &[u8]> + '_ {
        let off = off.min(self.len());
        let (i, end) = if off == 0 {
            (0, 0)
        } else {
            let (i, r) = self.locate(off - 1);
            (i + 1, r + 1)
        };
        self.pieces[..i].iter().rev().enumerate().map(move |(k, p)| {
            let s = self.slice(p);
            if k == 0 { &s[..end as usize] } else { s }
        })
    }

    pub fn byte_at(&self, off: u64) -> Option<u8> {
        if off >= self.len() {
            return None;
        }
        let (i, rel) = self.locate(off);
        Some(self.slice(&self.pieces[i])[rel as usize])
    }

    pub fn read(&self, a: u64, b: u64) -> Vec<u8> {
        let b = b.min(self.len());
        if a >= b {
            return Vec::new();
        }
        let mut need = (b - a) as usize;
        let mut out = Vec::with_capacity(need);
        for c in self.chunks_from(a) {
            let t = need.min(c.len());
            out.extend_from_slice(&c[..t]);
            need -= t;
            if need == 0 {
                break;
            }
        }
        out
    }

    /// First byte position >= from
    pub fn find_byte(&self, byte: u8, from: u64) -> Option<u64> {
        let mut off = from;
        for c in self.chunks_from(from) {
            if let Some(p) = memchr(byte, c) {
                return Some(off + p as u64);
            }
            off += c.len() as u64;
        }
        None
    }

    /// Last byte position < before
    pub fn rfind_byte(&self, byte: u8, before: u64) -> Option<u64> {
        let mut end = before.min(self.len());
        for c in self.chunks_before(before) {
            let start = end - c.len() as u64;
            if let Some(p) = memrchr(byte, c) {
                return Some(start + p as u64);
            }
            end = start;
        }
        None
    }

    /// Search a substring from from (may cross piece boundaries)
    pub fn find(&self, needle: &[u8], from: u64) -> Option<u64> {
        self.find_in(needle, from, u64::MAX)
    }

    /// First match lying entirely within [from, end)
    pub fn find_in(&self, needle: &[u8], from: u64, end: u64) -> Option<u64> {
        self.find_pat(&Pattern::exact(needle), from, end)
    }

    /// Same as find_in with a configurable case sensitivity
    pub fn find_pat(&self, pat: &Pattern, from: u64, end: u64) -> Option<u64> {
        let end = end.min(self.len());
        if pat.is_empty() || from >= end || end - from < pat.len() as u64 {
            return None;
        }
        let keep = pat.len() - 1;
        let mut carry: Vec<u8> = Vec::new();
        let mut carry_start = from;
        let mut off = from;
        for c in self.chunks_from(from) {
            if off >= end {
                break;
            }
            // do not scan past end
            let c = &c[..c.len().min((end - off) as usize)];
            if !carry.is_empty() {
                let mut j = carry.clone();
                j.extend_from_slice(&c[..keep.min(c.len())]);
                if let Some(p) = pat.find(&j) {
                    return Some(carry_start + p as u64);
                }
            }
            if let Some(p) = pat.find(c) {
                return Some(off + p as u64);
            }
            if keep > 0 {
                if c.len() >= keep {
                    carry.clear();
                    carry.extend_from_slice(&c[c.len() - keep..]);
                    carry_start = off + (c.len() - keep) as u64;
                } else {
                    carry.extend_from_slice(c);
                    if carry.len() > keep {
                        let d = carry.len() - keep;
                        carry.drain(..d);
                        carry_start += d as u64;
                    }
                }
            }
            off += c.len() as u64;
        }
        None
    }

    /// Reverse search: last match lying entirely within [0, end) (may cross piece boundaries)
    pub fn rfind(&self, needle: &[u8], end: u64) -> Option<u64> {
        self.rfind_in(needle, 0, end)
    }

    /// Reverse search: last match lying entirely within [lo, end).
    ///
    /// memchr's reverse search (FinderRev) lacks the SIMD prefilter of forward search and is much slower,
    /// so this scans blocks from back to front and uses a forward Finder to find the last match in each.
    /// Blocks double from RFIND_MIN_BLOCK to RFIND_MAX_BLOCK:
    /// common words are found in the first small block, rare words keep high throughput with large blocks.
    pub fn rfind_in(&self, needle: &[u8], lo: u64, end: u64) -> Option<u64> {
        self.rfind_pat(&Pattern::exact(needle), lo, end)
    }

    /// Same as rfind_in with a configurable case sensitivity
    pub fn rfind_pat(&self, pat: &Pattern, lo: u64, end: u64) -> Option<u64> {
        let end = end.min(self.len());
        let n = pat.len() as u64;
        if pat.is_empty() || lo >= end || end - lo < n {
            return None;
        }
        let mut block = RFIND_MIN_BLOCK;
        // Match starts searched this round: [bs, hs)
        let mut hs = end - n + 1;
        while hs > lo {
            let bs = lo.max(hs.saturating_sub(block));
            // Matches starting in [bs, hs) extend at most to hs + n - 1
            if let Some(p) = self.last_in(pat, bs, hs + n - 1) {
                return Some(p);
            }
            hs = bs;
            block = (block * 2).min(RFIND_MAX_BLOCK);
        }
        None
    }

    /// Last (possibly overlapping) match in [a, b). Scans the mmap / add buffer per piece without copying.
    fn last_in(&self, pat: &Pattern, a: u64, b: u64) -> Option<u64> {
        let keep = pat.len() - 1;
        let mut last = None;
        // Last match (overlap allowed) in slice d (starting at base)
        let mut scan = |d: &[u8], base: u64| {
            if let Some(p) = pat.find_last(d) {
                last = Some(base + p as u64);
            }
        };
        let mut carry: Vec<u8> = Vec::new();
        let mut carry_start = a;
        let mut off = a;
        for c in self.chunks_from(a) {
            if off >= b {
                break;
            }
            let c = &c[..c.len().min((b - off) as usize)];
            // Match across a piece boundary: tail of the previous piece + head of this one
            if !carry.is_empty() {
                let mut j = carry.clone();
                j.extend_from_slice(&c[..keep.min(c.len())]);
                scan(&j, carry_start);
            }
            scan(c, off);
            if keep > 0 {
                carry.extend_from_slice(&c[c.len().saturating_sub(keep)..]);
                if carry.len() > keep {
                    let d = carry.len() - keep;
                    carry.drain(..d);
                }
                carry_start = off + c.len() as u64 - carry.len() as u64;
            }
            off += c.len() as u64;
        }
        last
    }

    fn sub(&self, p: &Piece, from: u64, to: u64) -> Piece {
        let start = p.start + from;
        let len = to - from;
        let nl = if from == 0 && to == p.len {
            p.nl
        } else {
            self.count_nl(p.src, start, start + len).unwrap_or(UNKNOWN)
        };
        Piece { src: p.src, start, len, nl }
    }

    /// Total lines (None until the index is ready)
    pub fn line_count(&self) -> Option<u64> {
        self.lines_ready.then(|| self.nl_starts.last().unwrap() + 1)
    }

    /// Line (0-based) containing off
    pub fn line_of(&self, off: u64) -> Option<u64> {
        if !self.lines_ready {
            return None;
        }
        if off >= self.len() {
            return Some(*self.nl_starts.last().unwrap());
        }
        let (i, rel) = self.locate(off);
        let p = &self.pieces[i];
        Some(self.nl_starts[i] + self.count_nl(p.src, p.start, p.start + rel)?)
    }

    /// Start offset of line (0-based); last line if out of range
    pub fn offset_of_line(&self, line: u64) -> Option<u64> {
        if !self.lines_ready {
            return None;
        }
        let line = line.min(*self.nl_starts.last().unwrap());
        if line == 0 {
            return Some(0);
        }
        let i = self.nl_starts.partition_point(|&n| n < line) - 1;
        let p = &self.pieces[i];
        let pos = self.nth_nl(p.src, p.start, p.start + p.len, line - self.nl_starts[i]);
        Some(self.starts[i] + (pos - p.start) + 1)
    }

    /// Write the current content to path's tmp file (can run on a snapshot in a background thread).
    /// Deletes the tmp file on failure or cancel. On success, pass to `Buffer::commit_save` to replace the original.
    pub fn write_tmp(&self, path: &Path, ctl: &SaveCtl) -> io::Result<Written> {
        let tmp = tmp_path(path);
        match self.write_to(&tmp, path, ctl) {
            Ok(prefix) => Ok(Written { tmp, path: path.to_path_buf(), prefix, version: self.version, keep_bak: false }),
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                Err(e)
            }
        }
    }

    fn write_to(&self, tmp: &Path, target: &Path, ctl: &SaveCtl) -> io::Result<Vec<u64>> {
        let f = File::create(tmp)?;
        // Target is NTFS-compressed: compress the tmp file too, so the full size is not needed while writing
        crate::core::fsutil::mirror_compression(target, &f);
        let mut w = BufWriter::with_capacity(8 << 20, f);
        // Build the new file's chunk newline index while writing, so line numbers are ready right after saving
        let mut prefix = vec![0u64];
        let (mut acc, mut fill) = (0u64, 0usize);
        for p in &self.pieces {
            let mut d = self.slice(p);
            // Write in 1 MiB units: responsive progress and cancel
            while !d.is_empty() {
                if ctl.cancel.load(Ordering::Relaxed) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, tr("已取消")));
                }
                let t = (CHUNK - fill).min(d.len());
                w.write_all(&d[..t])?;
                acc += cnt(&d[..t]);
                fill += t;
                if fill == CHUNK {
                    prefix.push(acc);
                    fill = 0;
                }
                d = &d[t..];
                ctl.written.fetch_add(t as u64, Ordering::Relaxed);
            }
        }
        if fill > 0 {
            prefix.push(acc);
        }
        let f = w.into_inner().map_err(|e| e.into_error())?;
        ctl.syncing.store(true, Ordering::Relaxed);
        f.sync_all()?;
        Ok(prefix)
    }
}

/// Background save progress and cancel
#[derive(Default)]
pub struct SaveCtl {
    pub cancel: AtomicBool,
    /// Bytes written
    pub written: AtomicU64,
    /// Data written, waiting for disk sync (sync_all, not cancellable)
    pub syncing: AtomicBool,
}

/// Written tmp file waiting to replace the original
pub struct Written {
    tmp: PathBuf,
    path: PathBuf,
    prefix: Vec<u64>,
    /// Content version that was written
    version: u64,
    /// Keep the original as name.bak after a successful replace
    pub keep_bak: bool,
}

/// Replacing the original failed
pub enum CommitError {
    /// Possibly the original's attributes (permissions, owner, ...) cannot be kept. Original unchanged, tmp kept; retry with ignore_merge
    MergeFailed(io::Error, Written),
    /// Other errors: original unchanged (or the message says where the file is); tmp file handled
    Other(io::Error),
}

impl CommitError {
    /// Not retrying: delete the kept tmp file and return the error
    pub fn into_io(self) -> io::Error {
        match self {
            CommitError::MergeFailed(e, w) => {
                w.discard();
                e
            }
            CommitError::Other(e) => e,
        }
    }
}

impl Written {
    /// Save target
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Abandon this save: delete the tmp file
    pub fn discard(self) {
        let _ = fs::remove_file(&self.tmp);
    }
}

impl Buffer {
    /// Write a tmp file, then atomically replace the original. Undo history is cleared on success.
    /// Synchronous save (terminal UI): reports an error directly if attributes cannot be kept
    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        let w = self.text.write_tmp(path, &SaveCtl::default())?;
        self.commit_save(w, false).map(|_| ()).map_err(CommitError::into_io)
    }

    /// Replace the target with the written tmp file and map the new file.
    /// All snapshots holding the old mmap must be dropped first (Windows cannot replace a mapped file).
    /// Refused if the document was edited after writing (new file no longer matches the pieces).
    /// `ignore_merge`: replace even if the original's attributes (permissions, owner, ...) cannot be kept.
    pub fn commit_save(&mut self, w: Written, ignore_merge: bool) -> Result<crate::core::fsutil::Backup, CommitError> {
        if self.in_memory() {
            // In-memory content may not be the file's bytes (e.g. decoded UTF-8), so it cannot switch to mapping the written file
            w.discard();
            return Err(CommitError::Other(io::Error::other(tr("記憶體緩衝區不能用 commit_save 存檔"))));
        }
        if w.version != self.version {
            w.discard();
            return Err(CommitError::Other(io::Error::other(tr("存檔期間文件被修改，已取消這次存檔"))));
        }
        // Windows cannot replace a mapped file: release the mmap first
        self.stop_indexer();
        let had_index = self.index.get().is_some();
        self.orig = None;
        // Use ReplaceFileW if the target exists: keeps compression, alternate streams, permissions, creation time, etc.
        let (e, stranded) = match crate::core::fsutil::replace(&w.path, &w.tmp, ignore_merge, w.keep_bak) {
            Ok(backup) => {
                let old = std::mem::replace(&mut self.file, w.path.clone());
                self.adopt(&w.path, w.prefix).map_err(CommitError::Other)?;
                self.dirty = false;
                // Previously continued from a recovery file (see below); now saved back successfully: delete it
                if is_recover_file(&old) && old != w.path {
                    let _ = fs::remove_file(&old);
                }
                return Ok(backup);
            }
            Err(crate::core::fsutil::ReplaceError::Failed(e)) => (e, false),
            Err(crate::core::fsutil::ReplaceError::Stranded(e)) => (e, true),
        };
        match map_file(&self.file) {
            // Original unchanged (save-as writes another file); pieces still valid
            Ok(m) => {
                self.orig = m;
                if !had_index {
                    self.start_indexer();
                }
                if stranded {
                    // The tmp file is the only copy of the new content: keep it (the error message lists its location)
                    return Err(CommitError::Other(e));
                }
                // Possibly only attributes could not be kept: keep the tmp file so the caller can ask and retry with ignore_merge
                // (read-only files also report "access denied", but not because of attributes; excluded)
                if !ignore_merge && crate::core::fsutil::may_be_merge_error(&e) && !crate::core::fsutil::is_readonly(&w.path) {
                    return Err(CommitError::MergeFailed(e, w));
                }
                w.discard();
                Err(CommitError::Other(e))
            }
            // The original is unreadable too (e.g. permissions changed or file moved during editing):
            // continue from the tmp file (it holds the full current content); stay "unsaved" to avoid losing edits
            Err(re) => {
                let src = if stranded {
                    w.tmp.clone()
                } else {
                    let rec = recover_path(&w.path);
                    if fs::rename(&w.tmp, &rec).is_ok() { rec } else { w.tmp.clone() }
                };
                self.file = src.clone();
                self.adopt(&src, w.prefix).map_err(CommitError::Other)?;
                self.dirty = true;
                Err(CommitError::Other(io::Error::other(trf!(
                    "{e}；而且無法重新讀取原檔（{re}）。目前的內容已保存在「{path}」，可用另存新檔存到別處",
                    e = e,
                    re = re,
                    path = src.display()
                ))))
            }
        }
    }

    /// Switch to mapping path (same content as the document), one piece left; clears undo history.
    /// Content unchanged, so the version stays: earlier search results (offsets) remain valid
    fn adopt(&mut self, path: &Path, prefix: Vec<u64>) -> io::Result<()> {
        self.undo.clear();
        self.redo.clear();
        self.cancel = Arc::new(AtomicBool::new(false));
        let t = &mut self.text;
        t.orig = map_file(path)?;
        t.add = AddStore::default();
        t.index = Arc::new(OnceLock::new());
        let _ = t.index.set(LineIndex { prefix });
        t.pieces = match &t.orig {
            Some(m) => vec![Piece { src: Src::Orig, start: 0, len: m.len() as u64, nl: UNKNOWN }],
            None => Vec::new(),
        };
        t.rebuild();
        Ok(())
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.stop_indexer();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use memchr::memmem;

    fn rnd(s: &mut u64) -> u64 {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        *s
    }

    fn tmpfile(name: &str, data: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bigedit_test_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        fs::write(&p, data).unwrap();
        p
    }

    fn gen_text(s: &mut u64, target: usize) -> Vec<u8> {
        let mut d = Vec::with_capacity(target + 300);
        while d.len() < target {
            let n = rnd(s) % 200;
            for _ in 0..n {
                d.push(b'a' + (rnd(s) % 26) as u8);
            }
            d.push(b'\n');
        }
        d
    }

    fn check(b: &Buffer, model: &[u8], s: &mut u64) {
        assert_eq!(b.len(), model.len() as u64);
        assert_eq!(b.read(0, b.len()), model);
        let line_starts: Vec<u64> = std::iter::once(0)
            .chain(memchr_iter(b'\n', model).map(|p| p as u64 + 1))
            .collect();
        assert_eq!(b.line_count().unwrap(), line_starts.len() as u64);
        for _ in 0..50 {
            let l = rnd(s) % line_starts.len() as u64;
            assert_eq!(b.offset_of_line(l).unwrap(), line_starts[l as usize]);
            let off = rnd(s) % (model.len() as u64 + 1);
            let expect = cnt(&model[..off as usize]);
            assert_eq!(b.line_of(off).unwrap(), expect);
            if !model.is_empty() {
                let a = (rnd(s) % model.len() as u64) as usize;
                let n = 1 + (rnd(s) % 6) as usize;
                let needle = &model[a..(a + n).min(model.len())];
                let from = (rnd(s) % (a as u64 + 1)) as usize;
                let exp = memmem::find(&model[from..], needle).map(|p| (p + from) as u64);
                assert_eq!(b.find(needle, from as u64), exp);
                let end = (rnd(s) % (model.len() as u64 + 1)) as usize;
                let exp = memmem::rfind(&model[..end], needle).map(|p| p as u64);
                assert_eq!(b.rfind(needle, end as u64), exp);
                // Limited range: matches must lie entirely within [lo, hi)
                let x = (rnd(s) % (model.len() as u64 + 1)) as usize;
                let y = (rnd(s) % (model.len() as u64 + 1)) as usize;
                let (lo, hi) = (x.min(y), x.max(y));
                let exp = memmem::find(&model[lo..hi], needle).map(|p| (p + lo) as u64);
                assert_eq!(b.find_in(needle, lo as u64, hi as u64), exp, "find_in {lo}..{hi}");
                let exp = memmem::rfind(&model[lo..hi], needle).map(|p| (p + lo) as u64);
                assert_eq!(b.rfind_in(needle, lo as u64, hi as u64), exp, "rfind_in {lo}..{hi}");
            }
        }
    }

    fn random_edits(b: &mut Buffer, model: &mut Vec<u8>, s: &mut u64, steps: usize, verify: bool) {
        for step in 0..steps {
            if step % 3 == 0 && !model.is_empty() {
                let a = rnd(s) % model.len() as u64;
                let e = (a + rnd(s) % 5000).min(model.len() as u64);
                b.delete(a, e);
                model.drain(a as usize..e as usize);
            } else {
                let pos = rnd(s) % (model.len() as u64 + 1);
                let n = (rnd(s) % 300) as usize;
                let t: Vec<u8> = (0..n).map(|_| if rnd(s) % 10 == 0 { b'\n' } else { b'X' }).collect();
                b.insert(pos, &t);
                model.splice(pos as usize..pos as usize, t);
            }
            if verify && step % 25 == 0 {
                check(b, model, s);
            }
        }
    }

    #[test]
    fn random_edits_match_model() {
        let mut s = 0x1234_5678_9abc_def0;
        let data = gen_text(&mut s, 3_500_000);
        let path = tmpfile("a.txt", &data);
        let mut b = Buffer::open(&path).unwrap();
        b.wait_index();
        let mut model = data.clone();
        check(&b, &model, &mut s);
        random_edits(&mut b, &mut model, &mut s, 400, true);
        check(&b, &model, &mut s);
        b.save(&path).unwrap();
        assert!(b.line_count().is_some(), "index must be ready right after saving");
        check(&b, &model, &mut s);
        assert_eq!(fs::read(&path).unwrap(), model);
        random_edits(&mut b, &mut model, &mut s, 100, true);
    }

    #[test]
    fn edits_before_index_ready() {
        let mut s = 42;
        let data = gen_text(&mut s, 5_000_000);
        let path = tmpfile("b.txt", &data);
        let mut b = Buffer::open(&path).unwrap();
        let mut model = data.clone();
        random_edits(&mut b, &mut model, &mut s, 200, false);
        b.wait_index();
        check(&b, &model, &mut s);
    }

    #[test]
    fn snapshots_are_isolated_from_later_edits() {
        let mut s = 0xfeed_beef;
        let data = gen_text(&mut s, 300_000);
        let path = tmpfile("snap.txt", &data);
        let mut b = Buffer::open(&path).unwrap();
        b.wait_index();
        let mut model = data.clone();
        let mut snaps: Vec<(Text, Vec<u8>)> = Vec::new();
        for round in 0..20 {
            random_edits(&mut b, &mut model, &mut s, 15, false);
            if round % 3 == 0 {
                b.checkpoint(0);
            }
            snaps.push((b.snapshot(), model.clone()));
        }
        // Undo is a change too: version increases, snapshot content unaffected
        let v = b.version();
        b.undo(0);
        assert!(b.version() > v);
        let mut last_ver = None;
        for (snap, m) in &snaps {
            assert_eq!(snap.len(), m.len() as u64);
            assert_eq!(snap.read(0, snap.len()), *m);
            let needle = &m[m.len() / 2..m.len() / 2 + 5];
            assert_eq!(snap.find(needle, 0), memmem::find(m, needle).map(|p| p as u64));
            assert_eq!(snap.rfind(needle, snap.len()), memmem::rfind(m, needle).map(|p| p as u64));
            if let Some(lv) = last_ver {
                assert!(snap.version() > lv, "version must increase");
            }
            last_ver = Some(snap.version());
        }
    }

    #[test]
    fn snapshot_used_by_other_thread_while_editing() {
        let mut s = 7;
        let data = gen_text(&mut s, 200_000);
        let path = tmpfile("thread.txt", &data);
        let mut b = Buffer::open(&path).unwrap();
        b.wait_index();
        b.insert(100, b"MARKER-ONE");
        let mut expect = data.clone();
        expect.splice(100..100, b"MARKER-ONE".iter().copied());
        let snap = b.snapshot();
        let h = std::thread::spawn(move || {
            let mut total = Vec::new();
            for c in snap.chunks_from(0) {
                total.extend_from_slice(c);
            }
            (total, snap.find(b"MARKER-ONE", 0), snap.find(b"MARKER-TWO", 0), snap.line_count())
        });
        // Main thread keeps editing heavily while a background thread reads (uses new add segments)
        for i in 0..2000u64 {
            b.insert(i * 50, b"MARKER-TWO\n");
        }
        let (total, one, two, lines) = h.join().unwrap();
        assert_eq!(total, expect);
        assert_eq!(one, Some(100));
        assert_eq!(two, None, "snapshot must not see later edits");
        assert_eq!(lines, Some(cnt(&expect) + 1));
        assert!(b.find(b"MARKER-TWO", 0).is_some());
    }

    #[test]
    fn add_segments_never_copied_and_typing_stays_compact() {
        let path = tmpfile("seg.txt", b"");
        let mut b = Buffer::open(&path).unwrap();
        b.wait_index();
        // Typing across several segments: content correct, piece count grows only with segments
        let mut model = Vec::new();
        for i in 0..(3 * ADD_SEG + 100) {
            let c = b'a' + (i % 26) as u8;
            let at = b.len();
            b.insert(at, &[c]);
            model.push(c);
        }
        assert_eq!(b.read(0, b.len()), model);
        assert!(b.text.pieces.len() <= 4, "pieces = {}", b.text.pieces.len());
        // With a snapshot sharing the last segment, new edits go to a new segment; the old one is not copied or modified
        let snap = b.snapshot();
        let last = snap.add.segs.last().unwrap().clone();
        let at = b.len();
        b.insert(at, b"xyz");
        assert!(Arc::ptr_eq(&last, snap.add.segs.last().unwrap()));
        assert_eq!(b.text.add.segs.len(), snap.add.segs.len() + 1);
        assert_eq!(snap.read(0, snap.len()), model);
        model.extend_from_slice(b"xyz");
        assert_eq!(b.read(0, b.len()), model);
        // A single paste larger than a segment gets its own segment
        let big = vec![b'Q'; ADD_SEG * 2 + 7];
        b.insert(5, &big);
        model.splice(5..5, big.iter().copied());
        assert_eq!(b.read(0, b.len()), model);
        assert_eq!(b.line_count(), Some(1));
    }

    #[test]
    fn rfind_overlap_and_block_boundaries() {
        // Overlapping matches: the last "aa" starts at 2
        let path = tmpfile("ov.txt", b"aaaa");
        let b = Buffer::open(&path).unwrap();
        assert_eq!(b.rfind(b"aa", 4), Some(2));
        assert_eq!(b.rfind_in(b"aa", 0, 3), Some(1));
        assert_eq!(b.rfind_in(b"aa", 3, 4), None);

        // Match straddling the boundary between two blocks
        let len = 3 * RFIND_MIN_BLOCK as usize;
        let needle = b"NEEDLE";
        for delta in 0..needle.len() as u64 + 1 {
            let mut data = vec![b'x'; len];
            let hs = (len - needle.len() + 1) as u64;
            let bs = hs - RFIND_MIN_BLOCK; // start of the first block
            let at = (bs - delta) as usize;
            data[at..at + needle.len()].copy_from_slice(needle);
            let path = tmpfile("edge.txt", &data);
            let mut b = Buffer::open(&path).unwrap();
            assert_eq!(b.rfind(needle, len as u64), Some(at as u64), "delta {delta}");
            // Across pieces: insert and delete in the middle of the match; content unchanged but split into pieces
            b.insert(at as u64 + 3, b"#");
            b.delete(at as u64 + 3, at as u64 + 4);
            assert_eq!(b.rfind(needle, len as u64), Some(at as u64), "pieces delta {delta}");
        }
    }

    #[test]
    fn undo_redo_and_empty() {
        let path = tmpfile("c.txt", b"");
        let mut b = Buffer::open(&path).unwrap();
        b.wait_index();
        assert_eq!(b.len(), 0);
        b.checkpoint(0);
        b.insert(0, b"hello\nworld");
        b.checkpoint(11);
        b.delete(0, 6);
        assert_eq!(b.read(0, 100), b"world");
        assert_eq!(b.undo(5), Some(11));
        assert_eq!(b.read(0, 100), b"hello\nworld");
        assert_eq!(b.undo(11), Some(0));
        assert_eq!(b.len(), 0);
        assert_eq!(b.redo(0), Some(11));
        assert_eq!(b.redo(11), Some(5));
        assert_eq!(b.read(0, 100), b"world");
        assert_eq!(b.line_count(), Some(1));
        b.save(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"world");
    }
}
