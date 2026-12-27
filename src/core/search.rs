//! Find all, by line: from a start position search forward / backward / half each way for up to N lines containing the query.
//!
//! - UI-independent; reads only a `Text` snapshot, so it can run in a background thread.
//! - Stops at line N+1 (to know "more follow") instead of scanning the whole file to count.
//! - Searches in fixed-size windows, checking cancel and reporting progress between windows.

use crate::core::buffer::Text;
use crate::core::pattern::Pattern;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

pub const MIN_LINES: usize = 10;
pub const MAX_LINES: usize = 2000;
pub const DEFAULT_LINES: usize = 200;
/// Max matches counted per line (avoids long counting on huge lines with many matches)
pub const MAX_COUNT_PER_LINE: u32 = 9999;

/// Search window size: cancel check and progress between windows (small in tests to exercise cross-window cases)
#[cfg(not(test))]
const WINDOW: u64 = 16 << 20;
#[cfg(test)]
const WINDOW: u64 = 1000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    /// From the start line (inclusive) onward
    After,
    /// Before the start line (exclusive)
    Before,
    /// N/2 lines before + N - N/2 lines after
    Around,
}

/// One result line
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// Line start offset
    pub line_start: u64,
    /// Line end: position of the newline (EOF if none)
    pub line_end: u64,
    /// Line number (0-based); None while the line index is not ready
    pub line_no: Option<u64>,
    /// Offset of the first match in this line
    pub first: u64,
    /// Number of matches in this line (capped at MAX_COUNT_PER_LINE)
    pub count: u32,
}

/// A batch of results
#[derive(Debug, Default)]
pub struct Batch {
    /// Top to bottom
    pub hits: Vec<Hit>,
    /// If more matching lines follow the last: start of the next forward batch (start of the next matching line)
    pub next_after: Option<u64>,
    /// If more matching lines precede the first: start of the next backward batch (start of the first line)
    pub next_before: Option<u64>,
    /// Document version at search time, used to detect stale results
    pub version: u64,
    /// Cancelled (hits holds what was found before cancel)
    pub cancelled: bool,
}

/// Background search control: cancel flag, progress (bytes scanned), partial results found so far
#[derive(Default)]
pub struct Ctl {
    pub cancel: AtomicBool,
    pub scanned: AtomicU64,
    /// Results added as found (in found order; "before" direction runs bottom-up)
    found: Mutex<Vec<Hit>>,
}

struct Cancelled;

impl Ctl {
    fn step(&self, bytes: u64) -> Result<(), Cancelled> {
        self.scanned.fetch_add(bytes, Ordering::Relaxed);
        if self.cancel.load(Ordering::Relaxed) {
            Err(Cancelled)
        } else {
            Ok(())
        }
    }

    fn publish(&self, h: &Hit) {
        if let Ok(mut f) = self.found.lock() {
            f.push(h.clone());
        }
    }
}

/// Text a find-all can run on in a background thread: the big-file snapshot (Text) or an editor rope snapshot.
/// Positions are byte offsets
pub trait Source: Send + 'static {
    fn len(&self) -> u64;
    fn version(&self) -> u64;
    fn line_start(&self, off: u64) -> u64;
    /// Last byte of the line break of off's line (EOF if none); +1 is the next line start
    fn line_end(&self, off: u64) -> u64;
    fn line_of(&self, off: u64) -> Option<u64>;
    /// First match lying entirely within [from, end)
    fn find_pat(&self, pat: &Pattern, from: u64, end: u64) -> Option<u64>;
    /// Last match lying entirely within [lo, end)
    fn rfind_pat(&self, pat: &Pattern, lo: u64, end: u64) -> Option<u64>;
    /// Fill in line numbers if an index finished after the snapshot
    fn refresh_lines(&mut self) {}
}

impl Source for Text {
    fn len(&self) -> u64 { Text::len(self) }
    fn version(&self) -> u64 { Text::version(self) }
    fn line_start(&self, off: u64) -> u64 { self.rfind_byte(b'\n', off).map_or(0, |p| p + 1) }
    fn line_end(&self, off: u64) -> u64 { self.find_byte(b'\n', off).unwrap_or(Text::len(self)) }
    fn line_of(&self, off: u64) -> Option<u64> { Text::line_of(self, off) }
    fn find_pat(&self, pat: &Pattern, from: u64, end: u64) -> Option<u64> { Text::find_pat(self, pat, from, end) }
    fn rfind_pat(&self, pat: &Pattern, lo: u64, end: u64) -> Option<u64> { Text::rfind_pat(self, pat, lo, end) }
    fn refresh_lines(&mut self) { Text::refresh_lines(self); }
}

fn line_start<S: Source>(t: &S, off: u64) -> u64 {
    t.line_start(off)
}

/// First match starting in [from, end); searched in windows so it can be cancelled
fn find_chunked<S: Source>(t: &S, pat: &Pattern, from: u64, end: u64, ctl: &Ctl) -> Result<Option<u64>, Cancelled> {
    let n = pat.len() as u64;
    let mut w = from;
    while w < end {
        let we = (w + WINDOW).min(end);
        // Matches starting in [w, we) extend at most to we + n - 1
        if let Some(p) = t.find_pat(pat, w, (we + n - 1).min(end)) {
            ctl.step(p - w)?;
            return Ok(Some(p));
        }
        ctl.step(we - w)?;
        w = we;
    }
    Ok(None)
}

/// Last match lying entirely within [lo, end); searched in windows so it can be cancelled
fn rfind_chunked<S: Source>(t: &S, pat: &Pattern, lo: u64, end: u64, ctl: &Ctl) -> Result<Option<u64>, Cancelled> {
    let n = pat.len() as u64;
    if end < lo + n {
        return Ok(None);
    }
    // Match starts searched in this window: [ws, hs)
    let mut hs = end - n + 1;
    while hs > lo {
        let ws = lo.max(hs.saturating_sub(WINDOW));
        if let Some(p) = t.rfind_pat(pat, ws, hs + n - 1) {
            ctl.step(hs - p)?;
            return Ok(Some(p));
        }
        ctl.step(hs - ws)?;
        hs = ws;
    }
    Ok(None)
}

/// Build one line result: first is the line's first match
fn make_hit<S: Source>(t: &S, pat: &Pattern, ls: u64, first: u64) -> Hit {
    let le = t.line_end(first);
    let mut count = 1;
    let mut q = first;
    while count < MAX_COUNT_PER_LINE {
        match t.find_pat(pat, q + 1, le) {
            Some(p) => {
                count += 1;
                q = p;
            }
            None => break,
        }
    }
    Hit { line_start: ls, line_end: le, line_no: t.line_of(ls), first, count }
}

/// From line start from onward, collect up to want lines. Returns (results, start of next batch)
fn collect_after<S: Source>(t: &S, pat: &Pattern, from: u64, want: usize, ctl: &Ctl, out: &mut Vec<Hit>) -> Result<Option<u64>, Cancelled> {
    let len = t.len();
    let mut pos = from;
    let mut got = 0;
    while pos < len {
        let Some(p) = find_chunked(t, pat, pos, len, ctl)? else { return Ok(None) };
        let ls = line_start(t, p);
        if got == want {
            // Line want+1: only confirms "more follow" and becomes the next batch start
            return Ok(Some(ls));
        }
        let hit = make_hit(t, pat, ls, p);
        pos = hit.line_end + 1;
        ctl.publish(&hit);
        out.push(hit);
        got += 1;
    }
    Ok(None)
}

/// From line start before backward (excluding before's line), collect up to want lines (added bottom-up to out).
/// Returns the start of the next backward batch
fn collect_before<S: Source>(t: &S, pat: &Pattern, before: u64, want: usize, ctl: &Ctl, out: &mut Vec<Hit>) -> Result<Option<u64>, Cancelled> {
    let mut limit = before;
    let mut got = 0;
    while limit > 0 {
        let Some(p) = rfind_chunked(t, pat, 0, limit, ctl)? else { return Ok(None) };
        if got == want {
            return Ok(Some(limit));
        }
        let ls = line_start(t, p);
        let le = t.line_end(ls);
        // First match in this line (falls back to p for special cases such as a query containing a newline)
        let first = t.find_pat(pat, ls, le.max(p + pat.len() as u64)).unwrap_or(p);
        let hit = make_hit(t, pat, ls, first);
        ctl.publish(&hit);
        out.push(hit);
        got += 1;
        limit = ls;
    }
    Ok(None)
}

/// Find all. start may be any offset; it is aligned to its line start.
pub fn search<S: Source>(t: &S, pat: &Pattern, start: u64, dir: Dir, lines: usize, ctl: &Ctl) -> Batch {
    let mut batch = Batch { version: t.version(), ..Default::default() };
    if pat.is_empty() {
        return batch;
    }
    let lines = lines.clamp(1, MAX_LINES);
    let ls0 = line_start(t, start.min(t.len()));
    let (n_before, n_after) = match dir {
        Dir::After => (0, lines),
        Dir::Before => (lines, 0),
        Dir::Around => (lines / 2, lines - lines / 2),
    };
    let mut before = Vec::new();
    let mut after = Vec::new();
    let r = (|| {
        if n_before > 0 {
            batch.next_before = collect_before(t, pat, ls0, n_before, ctl, &mut before)?;
        }
        if n_after > 0 {
            batch.next_after = collect_after(t, pat, ls0, n_after, ctl, &mut after)?;
        }
        Ok::<(), Cancelled>(())
    })();
    batch.cancelled = r.is_err();
    before.reverse();
    batch.hits = before;
    batch.hits.append(&mut after);
    batch
}

/// Background search job.
///
/// Holds a document snapshot (and thus the original's mmap), so call `cancel_and_wait` before saving,
/// otherwise Windows cannot replace the still-mapped original. Drop also cancels and waits.
pub struct Job {
    ctl: Arc<Ctl>,
    handle: Option<JoinHandle<Batch>>,
    total: u64,
}

impl Job {
    /// Start searching in a background thread on a snapshot (`Buffer::snapshot()` or `EdDoc::snapshot()`).
    pub fn spawn<S: Source>(mut text: S, pat: Pattern, start: u64, dir: Dir, lines: usize) -> Job {
        let ctl = Arc::new(Ctl::default());
        // Progress denominator: max bytes scanned
        let total = match dir {
            Dir::After => text.len().saturating_sub(start),
            Dir::Before => start.min(text.len()),
            Dir::Around => text.len(),
        }
        .max(1);
        let c = ctl.clone();
        let handle = std::thread::spawn(move || {
            // The line index may have finished after the snapshot: fill in line numbers
            text.refresh_lines();
            search(&text, &pat, start, dir, lines, &c)
        });
        Job { ctl, handle: Some(handle), total }
    }

    /// Progress 0..1
    pub fn progress(&self) -> f32 {
        (self.ctl.scanned.load(Ordering::Relaxed) as f64 / self.total as f64).min(1.0) as f32
    }

    /// Partial results found so far (sorted top to bottom)
    pub fn partial(&self) -> Vec<Hit> {
        let mut v = self.ctl.found.lock().map(|f| f.clone()).unwrap_or_default();
        v.sort_by_key(|h| h.line_start);
        v
    }

    /// Lines found so far (no copy; lets the UI decide whether to refresh)
    pub fn found_count(&self) -> usize {
        self.ctl.found.lock().map_or(0, |f| f.len())
    }

    /// Returns the result when done (only once); None while running
    pub fn poll(&mut self) -> Option<Batch> {
        if self.handle.as_ref()?.is_finished() {
            return self.handle.take()?.join().ok();
        }
        None
    }

    #[cfg(test)]
    pub fn is_running(&self) -> bool {
        self.handle.is_some()
    }

    pub fn cancel(&self) {
        self.ctl.cancel.store(true, Ordering::Relaxed);
    }

    /// Cancel and wait for the background thread (snapshot and mmap released afterwards). Returns results found before cancel.
    pub fn cancel_and_wait(&mut self) -> Option<Batch> {
        self.cancel();
        self.handle.take()?.join().ok()
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel_and_wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::Buffer;

    /// Test helper: case-sensitive search
    fn search(t: &Text, n: &[u8], start: u64, dir: Dir, lines: usize, ctl: &Ctl) -> Batch {
        super::search(t, &Pattern::exact(n), start, dir, lines, ctl)
    }

    fn rnd(s: &mut u64) -> u64 {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        *s
    }

    fn open(name: &str, data: &[u8]) -> Buffer {
        let dir = std::env::temp_dir().join(format!("bigedit_search_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, data).unwrap();
        let mut b = Buffer::open(&p).unwrap();
        b.wait_index();
        b
    }

    /// Brute force: per line (start, end, line, first match, count)
    fn model_lines(m: &[u8], needle: &[u8]) -> Vec<(u64, u64, u64, u64, u32)> {
        let mut out = Vec::new();
        let mut ls = 0usize;
        let mut no = 0u64;
        loop {
            let le = memchr::memchr(b'\n', &m[ls..]).map_or(m.len(), |p| ls + p);
            let line = &m[ls..le];
            let hits: Vec<usize> = (0..line.len()).filter(|&i| line[i..].starts_with(needle)).collect();
            if !hits.is_empty() {
                let c = (hits.len() as u32).min(MAX_COUNT_PER_LINE);
                out.push((ls as u64, le as u64, no, (ls + hits[0]) as u64, c));
            }
            if le == m.len() {
                break;
            }
            ls = le + 1;
            no += 1;
        }
        out
    }

    fn as_tuples(b: &Batch) -> Vec<(u64, u64, u64, u64, u32)> {
        b.hits.iter().map(|h| (h.line_start, h.line_end, h.line_no.unwrap(), h.first, h.count)).collect()
    }

    fn gen(s: &mut u64, lines: usize) -> Vec<u8> {
        let words: [&[u8]; 6] = [b"foo", b"bar", b"needle", b"nee", b"dle", b"x"];
        let mut d = Vec::new();
        for _ in 0..lines {
            for _ in 0..rnd(s) % 12 {
                d.extend_from_slice(words[(rnd(s) % 6) as usize]);
                d.push(if rnd(s) % 7 == 0 { b'\r' } else { b' ' });
            }
            d.push(b'\n');
        }
        d
    }

    #[test]
    fn matches_model_in_all_directions_with_continuation() {
        let mut s = 99;
        let data = gen(&mut s, 3000);
        let mut b = open("all.txt", &data);
        // Split into many pieces to verify cross-piece correctness
        let mut model = data.clone();
        for _ in 0..40 {
            let pos = rnd(&mut s) % (model.len() as u64);
            let ins: &[u8] = if rnd(&mut s) % 2 == 0 { b"needle" } else { b"ne" };
            b.insert(pos, ins);
            model.splice(pos as usize..pos as usize, ins.iter().copied());
        }
        let t = b.snapshot();
        let ctl = Ctl::default();
        for needle in [&b"needle"[..], b"nee", b"e", b"x ", b"zzz"] {
            let all = model_lines(&model, needle);
            for _ in 0..30 {
                let start = rnd(&mut s) % (model.len() as u64 + 1);
                let ls0 = memchr::memrchr(b'\n', &model[..start as usize]).map_or(0, |p| p + 1) as u64;
                let want = 1 + (rnd(&mut s) % 40) as usize;
                let split = all.partition_point(|l| l.0 < ls0);
                let (prev, next) = (&all[..split], &all[split..]);

                // after
                let r = search(&t, needle, start, Dir::After, want, &ctl);
                let exp = &next[..want.min(next.len())];
                assert_eq!(as_tuples(&r), exp, "after {:?}", needle);
                assert_eq!(r.next_after, next.get(want).map(|l| l.0));
                assert_eq!(r.next_before, None);
                assert!(!r.cancelled);

                // before
                let r = search(&t, needle, start, Dir::Before, want, &ctl);
                let exp = &prev[prev.len().saturating_sub(want)..];
                assert_eq!(as_tuples(&r), exp, "before {:?}", needle);
                assert_eq!(r.next_before, (prev.len() > want).then(|| exp[0].0));

                // half each way
                let r = search(&t, needle, start, Dir::Around, want, &ctl);
                let (nb, na) = (want / 2, want - want / 2);
                let mut exp = prev[prev.len().saturating_sub(nb)..].to_vec();
                if nb == 0 {
                    exp.clear();
                }
                exp.extend_from_slice(&next[..na.min(next.len())]);
                assert_eq!(as_tuples(&r), exp, "around {:?}", needle);
            }

            // Continuation: batches forward cover every matching line exactly once
            let mut got = Vec::new();
            let mut from = Some(0);
            while let Some(f) = from {
                let r = search(&t, needle, f, Dir::After, 7, &ctl);
                got.extend(as_tuples(&r));
                from = r.next_after;
            }
            assert_eq!(got, all, "after continuation {:?}", needle);

            // Continuation: batches backward from EOF ("before" excludes the start line, so "after" adds the last line)
            let end = model.len() as u64;
            let mut got = as_tuples(&search(&t, needle, end, Dir::After, MAX_LINES, &ctl));
            let mut from = Some(end);
            while let Some(f) = from {
                let r = search(&t, needle, f, Dir::Before, 9, &ctl);
                let mut chunk = as_tuples(&r);
                chunk.append(&mut got);
                got = chunk;
                from = r.next_before;
            }
            assert_eq!(got, all, "before continuation {:?}", needle);
        }
    }

    #[test]
    fn line_numbers_counts_and_edges() {
        let b = open("edge.txt", b"aa aa aa\r\nno\nxaa\naa");
        let t = b.snapshot();
        let ctl = Ctl::default();
        let r = search(&t, b"aa", 0, Dir::After, 10, &ctl);
        let rows: Vec<_> = r.hits.iter().map(|h| (h.line_no, h.count, h.first)).collect();
        // Line 0 has 3 matches (unaffected by \r), line 2 has 1, last line (no newline) has 1
        assert_eq!(rows, vec![(Some(0), 3, 0), (Some(2), 1, 14), (Some(3), 1, 17)]);
        assert_eq!(r.hits[0].line_end, 9, "line end is the position of \\n");
        assert_eq!(r.hits[2].line_end, t.len());
        // Overlapping count: "aa" in "aaaa" has 3 matches
        let b2 = open("ov.txt", b"aaaa\n");
        let r = search(&b2.snapshot(), b"aa", 0, Dir::After, 10, &ctl);
        assert_eq!(r.hits[0].count, 3);
        // Empty query, empty file
        assert!(search(&t, b"", 0, Dir::After, 10, &ctl).hits.is_empty());
        let e = open("empty.txt", b"");
        let r = search(&e.snapshot(), b"aa", 0, Dir::Around, 10, &ctl);
        assert!(r.hits.is_empty() && r.next_after.is_none() && r.next_before.is_none());
    }

    #[test]
    fn ignore_case() {
        let mut b = open("case.txt", b"Key\nno\nkEY key\nKEX\n");
        b.insert(9, b"y k"); // line 3 becomes "kE" + "y k" + "Y key"; "kEy" spans pieces
        let t = b.snapshot();
        let rows = |r: Batch| r.hits.iter().map(|h| (h.line_no.unwrap(), h.first, h.count)).collect::<Vec<_>>();
        let p = Pattern::new(b"key", false);
        let exp = vec![(0, 0, 1), (2, 7, 2)];
        assert_eq!(rows(super::search(&t, &p, 0, Dir::After, 10, &Ctl::default())), exp);
        assert_eq!(rows(super::search(&t, &p, t.len(), Dir::Before, 10, &Ctl::default())), exp);
        // Match case: only "key"
        let p = Pattern::new(b"key", true);
        assert_eq!(rows(super::search(&t, &p, 0, Dir::After, 10, &Ctl::default())), vec![(2, 14, 1)]);
    }

    #[test]
    fn count_is_capped_on_huge_lines() {
        let data = b"ab".repeat(MAX_COUNT_PER_LINE as usize + 500);
        let b = open("cap.txt", &data);
        let r = search(&b.snapshot(), b"ab", 0, Dir::After, 10, &Ctl::default());
        assert_eq!(r.hits.len(), 1);
        assert_eq!(r.hits[0].count, MAX_COUNT_PER_LINE);
    }

    fn wait(job: &mut Job) -> Batch {
        let t = std::time::Instant::now();
        loop {
            if let Some(b) = job.poll() {
                return b;
            }
            assert!(t.elapsed().as_secs() < 30, "background search timed out");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn background_job_matches_direct_search() {
        let mut s = 31;
        let data = gen(&mut s, 5000);
        let mut b = open("job.txt", &data);
        b.insert(10, b"needle");
        let ctl = Ctl::default();
        for dir in [Dir::After, Dir::Before, Dir::Around] {
            let start = data.len() as u64 / 2;
            let direct = search(&b.snapshot(), b"needle", start, dir, 50, &ctl);
            let mut job = Job::spawn(b.snapshot(), Pattern::exact(b"needle"), start, dir, 50);
            // Main thread keeps editing while running; results unaffected
            for i in 0..200 {
                b.insert(i * 7, b"needle");
            }
            let r = wait(&mut job);
            assert_eq!(r.hits, direct.hits, "{dir:?}");
            assert_eq!((r.next_after, r.next_before), (direct.next_after, direct.next_before));
            assert_eq!(r.version, direct.version);
            // Partial results while running must equal the final result when done
            assert_eq!(job.partial(), r.hits);
            assert_eq!(job.found_count(), r.hits.len());
            assert!(job.poll().is_none(), "result returned only once");
            assert!(!job.is_running());
        }
    }

    #[test]
    fn job_progress_and_cancel_then_save() {
        let mut s = 77;
        let data = gen(&mut s, 20000);
        let dir = std::env::temp_dir().join(format!("bigedit_search_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("jobsave.txt");
        std::fs::write(&path, &data).unwrap();
        let mut b = Buffer::open(&path).unwrap();
        b.wait_index();

        // Not found: progress is 100% when done
        let mut job = Job::spawn(b.snapshot(), Pattern::exact(b"no-such-thing"), 0, Dir::After, 10);
        let r = wait(&mut job);
        assert!(r.hits.is_empty() && !r.cancelled);
        assert_eq!(job.progress(), 1.0);

        // After cancel and wait, the snapshot (and its mmap) is released, so a save can replace the original
        let mut job = Job::spawn(b.snapshot(), Pattern::exact(b"no-such-thing"), 0, Dir::Around, 10);
        let r = job.cancel_and_wait().expect("batch");
        assert!(r.hits.is_empty());
        assert!(!job.is_running());
        b.insert(0, b"saved ");
        b.save(&path).unwrap();
        assert!(std::fs::read(&path).unwrap().starts_with(b"saved "));

        // Dropping a running Job: Drop cancels and waits without hanging
        let job = Job::spawn(b.snapshot(), Pattern::exact(b"no-such-thing"), 0, Dir::After, 10);
        drop(job);
        b.insert(0, b"again ");
        b.save(&path).unwrap();
    }

    #[test]
    fn cancel_and_progress_and_version() {
        let mut s = 5;
        let data = gen(&mut s, 2000);
        let mut b = open("cancel.txt", &data);
        let ctl = Ctl::default();
        let r = search(&b.snapshot(), b"no-such-thing", 0, Dir::After, 10, &ctl);
        assert!(r.hits.is_empty() && !r.cancelled);
        // Not found: the whole file is scanned exactly once
        assert_eq!(ctl.scanned.load(Ordering::Relaxed), data.len() as u64);
        let ctl = Ctl::default();
        ctl.cancel.store(true, Ordering::Relaxed);
        let r = search(&b.snapshot(), b"no-such-thing", 0, Dir::Around, 10, &ctl);
        assert!(r.cancelled);
        // Version: a snapshot after an edit has a different version
        let v0 = b.snapshot().version();
        b.insert(0, b"x");
        let r = search(&b.snapshot(), b"x", 0, Dir::After, 10, &Ctl::default());
        assert_ne!(r.version, v0);
    }
}
