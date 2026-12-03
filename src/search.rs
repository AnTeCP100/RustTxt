//! 搜尋全部：以「行」為單位，從起點往後 / 往前 / 前後各半，找出最多 N 行含有關鍵字的行。
//!
//! - 與介面無關，只讀取 `Text` 快照，可以在背景執行緒執行。
//! - 找到第 N+1 行就停（用來判斷「後面還有」），不會為了計數掃完整個檔案。
//! - 以固定大小的視窗分段搜尋，每段之間檢查取消並回報進度。

use crate::buffer::Text;
use crate::pattern::Pattern;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

pub const MIN_LINES: usize = 10;
pub const MAX_LINES: usize = 2000;
pub const DEFAULT_LINES: usize = 200;
/// 同一行最多計數到這個數字（超長單行有大量符合時，避免花太多時間計數）
pub const MAX_COUNT_PER_LINE: u32 = 9999;

/// 每段搜尋視窗的大小：段與段之間檢查取消、回報進度（測試時設小，讓跨視窗的情況被測到）
#[cfg(not(test))]
const WINDOW: u64 = 16 << 20;
#[cfg(test)]
const WINDOW: u64 = 1000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    /// 起點所在行（含）之後
    After,
    /// 起點所在行之前（不含該行）
    Before,
    /// 之前 N/2 行 + 之後 N - N/2 行
    Around,
}

/// 一行搜尋結果
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// 行首位移
    pub line_start: u64,
    /// 行尾：換行字元的位置（沒有換行時為檔尾）
    pub line_end: u64,
    /// 行號（0-based）；行索引尚未完成時為 None
    pub line_no: Option<u64>,
    /// 這一行第一個符合處的位移
    pub first: u64,
    /// 這一行有幾處符合（上限 MAX_COUNT_PER_LINE）
    pub count: u32,
}

/// 一批搜尋結果
#[derive(Debug, Default)]
pub struct Batch {
    /// 由上到下排列
    pub hits: Vec<Hit>,
    /// 最後一行之後還有符合的行時：下一批「往後找」的起點（下一個符合行的行首）
    pub next_after: Option<u64>,
    /// 第一行之前還有符合的行時：下一批「往前找」的起點（第一行的行首）
    pub next_before: Option<u64>,
    /// 搜尋時文件的版本號，用來判斷結果是否過期
    pub version: u64,
    /// 被取消（hits 為取消前已找到的部分）
    pub cancelled: bool,
}

/// 背景搜尋的控制：取消旗標、進度（已掃描的位元組數）、已找到的部分結果
#[derive(Default)]
pub struct Ctl {
    pub cancel: AtomicBool,
    pub scanned: AtomicU64,
    /// 邊找邊加入的結果（順序為找到的順序；「之前」方向是由下往上）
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

fn line_start(t: &Text, off: u64) -> u64 {
    t.rfind_byte(b'\n', off).map_or(0, |p| p + 1)
}

/// 起點在 [from, end) 內的第一個符合處；分段搜尋以便取消
fn find_chunked(t: &Text, pat: &Pattern, from: u64, end: u64, ctl: &Ctl) -> Result<Option<u64>, Cancelled> {
    let n = pat.len() as u64;
    let mut w = from;
    while w < end {
        let we = (w + WINDOW).min(end);
        // 起點在 [w, we) 的符合處，資料最多延伸到 we + n - 1
        if let Some(p) = t.find_pat(pat, w, (we + n - 1).min(end)) {
            ctl.step(p - w)?;
            return Ok(Some(p));
        }
        ctl.step(we - w)?;
        w = we;
    }
    Ok(None)
}

/// 完整落在 [lo, end) 內的最後一個符合處；分段搜尋以便取消
fn rfind_chunked(t: &Text, pat: &Pattern, lo: u64, end: u64, ctl: &Ctl) -> Result<Option<u64>, Cancelled> {
    let n = pat.len() as u64;
    if end < lo + n {
        return Ok(None);
    }
    // 本段要找的符合起點範圍是 [ws, hs)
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

/// 建立一行的結果：first 是這一行第一個符合處
fn make_hit(t: &Text, pat: &Pattern, ls: u64, first: u64) -> Hit {
    let le = t.find_byte(b'\n', first).unwrap_or(t.len());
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

/// 從行首 from 往後，收集最多 want 行。回傳 (結果, 下一批的起點)
fn collect_after(t: &Text, pat: &Pattern, from: u64, want: usize, ctl: &Ctl, out: &mut Vec<Hit>) -> Result<Option<u64>, Cancelled> {
    let len = t.len();
    let mut pos = from;
    let mut got = 0;
    while pos < len {
        let Some(p) = find_chunked(t, pat, pos, len, ctl)? else { return Ok(None) };
        let ls = line_start(t, p);
        if got == want {
            // 第 want+1 行：只用來確認「後面還有」，並當作下一批的起點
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

/// 從行首 before 往前（不含 before 所在行），收集最多 want 行（由下往上加入 out）。
/// 回傳往前找下一批的起點
fn collect_before(t: &Text, pat: &Pattern, before: u64, want: usize, ctl: &Ctl, out: &mut Vec<Hit>) -> Result<Option<u64>, Cancelled> {
    let mut limit = before;
    let mut got = 0;
    while limit > 0 {
        let Some(p) = rfind_chunked(t, pat, 0, limit, ctl)? else { return Ok(None) };
        if got == want {
            return Ok(Some(limit));
        }
        let ls = line_start(t, p);
        let le = t.find_byte(b'\n', ls).unwrap_or(t.len());
        // 這一行的第一個符合處（關鍵字含換行等特殊情況時退回 p）
        let first = t.find_pat(pat, ls, le.max(p + pat.len() as u64)).unwrap_or(p);
        let hit = make_hit(t, pat, ls, first);
        ctl.publish(&hit);
        out.push(hit);
        got += 1;
        limit = ls;
    }
    Ok(None)
}

/// 搜尋全部。start 可以是任意位移，會對齊到所在行的行首。
pub fn search(t: &Text, pat: &Pattern, start: u64, dir: Dir, lines: usize, ctl: &Ctl) -> Batch {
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

/// 背景搜尋工作。
///
/// 持有文件快照（也就持有原檔的 mmap），所以存檔前必須先 `cancel_and_wait`，
/// 否則 Windows 無法取代仍被映射的原檔。Drop 時也會自動取消並等待結束。
pub struct Job {
    ctl: Arc<Ctl>,
    handle: Option<JoinHandle<Batch>>,
    total: u64,
}

impl Job {
    /// 在背景執行緒開始搜尋。text 應為 `Buffer::snapshot()` 取得的快照。
    pub fn spawn(mut text: Text, pat: Pattern, start: u64, dir: Dir, lines: usize) -> Job {
        let ctl = Arc::new(Ctl::default());
        // 進度的分母：最多掃過的位元組數
        let total = match dir {
            Dir::After => text.len().saturating_sub(start),
            Dir::Before => start.min(text.len()),
            Dir::Around => text.len(),
        }
        .max(1);
        let c = ctl.clone();
        let handle = std::thread::spawn(move || {
            // 快照建立後行索引可能已完成：補上行號
            text.refresh_lines();
            search(&text, &pat, start, dir, lines, &c)
        });
        Job { ctl, handle: Some(handle), total }
    }

    /// 進度 0..1
    pub fn progress(&self) -> f32 {
        (self.ctl.scanned.load(Ordering::Relaxed) as f64 / self.total as f64).min(1.0) as f32
    }

    /// 目前已找到的部分結果（由上到下排序）
    pub fn partial(&self) -> Vec<Hit> {
        let mut v = self.ctl.found.lock().map(|f| f.clone()).unwrap_or_default();
        v.sort_by_key(|h| h.line_start);
        v
    }

    /// 已找到的行數（不複製結果，給畫面判斷是否需要更新）
    pub fn found_count(&self) -> usize {
        self.ctl.found.lock().map_or(0, |f| f.len())
    }

    /// 完成時回傳結果（只會回傳一次）；尚未完成回傳 None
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

    /// 取消並等待背景執行緒結束（之後快照與 mmap 都已釋放）。回傳取消前已完成的結果。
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
    use crate::buffer::Buffer;

    /// 測試用：大小寫需一致的搜尋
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

    /// 暴力解：每一行 (行首, 行尾, 行號, 第一個符合處, 符合數)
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
        // 打散成多個 piece，確保跨 piece 也正確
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

                // 之後
                let r = search(&t, needle, start, Dir::After, want, &ctl);
                let exp = &next[..want.min(next.len())];
                assert_eq!(as_tuples(&r), exp, "after {:?}", needle);
                assert_eq!(r.next_after, next.get(want).map(|l| l.0));
                assert_eq!(r.next_before, None);
                assert!(!r.cancelled);

                // 之前
                let r = search(&t, needle, start, Dir::Before, want, &ctl);
                let exp = &prev[prev.len().saturating_sub(want)..];
                assert_eq!(as_tuples(&r), exp, "before {:?}", needle);
                assert_eq!(r.next_before, (prev.len() > want).then(|| exp[0].0));

                // 前後各半
                let r = search(&t, needle, start, Dir::Around, want, &ctl);
                let (nb, na) = (want / 2, want - want / 2);
                let mut exp = prev[prev.len().saturating_sub(nb)..].to_vec();
                if nb == 0 {
                    exp.clear();
                }
                exp.extend_from_slice(&next[..na.min(next.len())]);
                assert_eq!(as_tuples(&r), exp, "around {:?}", needle);
            }

            // 接續：一批一批往後找，剛好涵蓋所有符合的行一次
            let mut got = Vec::new();
            let mut from = Some(0);
            while let Some(f) = from {
                let r = search(&t, needle, f, Dir::After, 7, &ctl);
                got.extend(as_tuples(&r));
                from = r.next_after;
            }
            assert_eq!(got, all, "after continuation {:?}", needle);

            // 接續：從檔尾一批一批往前找（「之前」不含起點那一行，所以最後一行用「之後」補上）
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
        // 第 0 行 3 處（不受 \r 影響），第 2 行 1 處，最後一行（無換行）1 處
        assert_eq!(rows, vec![(Some(0), 3, 0), (Some(2), 1, 14), (Some(3), 1, 17)]);
        assert_eq!(r.hits[0].line_end, 9, "行尾是 \\n 的位置");
        assert_eq!(r.hits[2].line_end, t.len());
        // 重疊計數：在 "aaaa" 找 "aa" 有 3 處
        let b2 = open("ov.txt", b"aaaa\n");
        let r = search(&b2.snapshot(), b"aa", 0, Dir::After, 10, &ctl);
        assert_eq!(r.hits[0].count, 3);
        // 空關鍵字、空檔案
        assert!(search(&t, b"", 0, Dir::After, 10, &ctl).hits.is_empty());
        let e = open("empty.txt", b"");
        let r = search(&e.snapshot(), b"aa", 0, Dir::Around, 10, &ctl);
        assert!(r.hits.is_empty() && r.next_after.is_none() && r.next_before.is_none());
    }

    #[test]
    fn ignore_case() {
        let mut b = open("case.txt", b"Key\nno\nkEY key\nKEX\n");
        b.insert(9, b"y k"); // 第 3 行變成 "kE" + "y k" + "Y key"，"kEy" 跨 piece
        let t = b.snapshot();
        let rows = |r: Batch| r.hits.iter().map(|h| (h.line_no.unwrap(), h.first, h.count)).collect::<Vec<_>>();
        let p = Pattern::new(b"key", false);
        let exp = vec![(0, 0, 1), (2, 7, 2)];
        assert_eq!(rows(super::search(&t, &p, 0, Dir::After, 10, &Ctl::default())), exp);
        assert_eq!(rows(super::search(&t, &p, t.len(), Dir::Before, 10, &Ctl::default())), exp);
        // 大小寫需一致：只有 "key"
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
            assert!(t.elapsed().as_secs() < 30, "背景搜尋逾時");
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
            // 背景執行時主執行緒繼續編輯，不影響結果
            for i in 0..200 {
                b.insert(i * 7, b"needle");
            }
            let r = wait(&mut job);
            assert_eq!(r.hits, direct.hits, "{dir:?}");
            assert_eq!((r.next_after, r.next_before), (direct.next_after, direct.next_before));
            assert_eq!(r.version, direct.version);
            // 邊找邊出現的部分結果，完成後應等於最終結果
            assert_eq!(job.partial(), r.hits);
            assert_eq!(job.found_count(), r.hits.len());
            assert!(job.poll().is_none(), "結果只回傳一次");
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

        // 找不到：完成時進度為 100%
        let mut job = Job::spawn(b.snapshot(), Pattern::exact(b"no-such-thing"), 0, Dir::After, 10);
        let r = wait(&mut job);
        assert!(r.hits.is_empty() && !r.cancelled);
        assert_eq!(job.progress(), 1.0);

        // 取消並等待後，快照（和它持有的 mmap）已釋放，存檔可以取代原檔
        let mut job = Job::spawn(b.snapshot(), Pattern::exact(b"no-such-thing"), 0, Dir::Around, 10);
        let r = job.cancel_and_wait().expect("batch");
        assert!(r.hits.is_empty());
        assert!(!job.is_running());
        b.insert(0, b"saved ");
        b.save(&path).unwrap();
        assert!(std::fs::read(&path).unwrap().starts_with(b"saved "));

        // 執行中直接丟掉 Job：Drop 會取消並等待，不會卡住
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
        // 找不到時剛好掃過整個檔案一次
        assert_eq!(ctl.scanned.load(Ordering::Relaxed), data.len() as u64);
        let ctl = Ctl::default();
        ctl.cancel.store(true, Ordering::Relaxed);
        let r = search(&b.snapshot(), b"no-such-thing", 0, Dir::Around, 10, &ctl);
        assert!(r.cancelled);
        // 版本號：修改後的快照版本不同
        let v0 = b.snapshot().version();
        b.insert(0, b"x");
        let r = search(&b.snapshot(), b"x", 0, Dir::After, 10, &Ctl::default());
        assert_ne!(r.version, v0);
    }
}
