//! Binary compare: offset-to-offset byte comparison of two files in a background thread.
//! Differences closer than GAP bytes are merged into one range; the tail of the longer file is one more range.

use std::fs::File;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

/// Differences at most this many equal bytes apart form one range
const GAP: u64 = 16;
/// Range count limit: past it, new differences extend the last range
const MAX_RANGES: usize = 1_000_000;
const CHUNK: usize = 1 << 20;

#[derive(Default)]
pub struct State {
    /// Sorted, non-overlapping difference ranges (offsets)
    pub ranges: Vec<Range<u64>>,
    /// Exact count of differing bytes, including the tail of the longer file
    pub diff_bytes: u64,
    /// Bytes compared so far
    pub scanned: u64,
    pub done: bool,
    pub error: Option<String>,
}

struct Shared {
    cancel: AtomicBool,
    state: Mutex<State>,
}

pub struct BinDiff {
    shared: Arc<Shared>,
    pub len: [u64; 2],
    handle: Option<JoinHandle<()>>,
}

impl BinDiff {
    pub fn start(a: &Path, b: &Path) -> std::io::Result<Self> {
        let len = [std::fs::metadata(a)?.len(), std::fs::metadata(b)?.len()];
        let shared = Arc::new(Shared { cancel: AtomicBool::new(false), state: Mutex::new(State::default()) });
        let (pa, pb, sh) = (a.to_path_buf(), b.to_path_buf(), shared.clone());
        let handle = std::thread::spawn(move || {
            if let Err(e) = run(&pa, &pb, &sh) {
                sh.state.lock().unwrap().error = Some(e.to_string());
            }
            sh.state.lock().unwrap().done = true;
        });
        Ok(BinDiff { shared, len, handle: Some(handle) })
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.shared.state.lock().unwrap()
    }

    /// Fraction compared (0..=1)
    pub fn progress(&self) -> f32 {
        let total = self.len[0].min(self.len[1]);
        let st = self.state();
        if st.done || total == 0 { 1.0 } else { st.scanned as f32 / total as f32 }
    }
}

impl Drop for BinDiff {
    fn drop(&mut self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn map(p: &PathBuf) -> std::io::Result<Option<memmap2::Mmap>> {
    let f = File::open(p)?;
    if f.metadata()?.len() == 0 {
        return Ok(None);
    }
    // SAFETY: read-only mapping; a file changed by another program only changes the compared bytes
    Ok(Some(unsafe { memmap2::Mmap::map(&f)? }))
}

fn run(a: &PathBuf, b: &PathBuf, sh: &Shared) -> std::io::Result<()> {
    let (ma, mb) = (map(a)?, map(b)?);
    let (a, b): (&[u8], &[u8]) = (ma.as_deref().unwrap_or(&[]), mb.as_deref().unwrap_or(&[]));
    let common = a.len().min(b.len());
    let mut off = 0;
    while off < common {
        if sh.cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let end = (off + CHUNK).min(common);
        let mut st = sh.state.lock().unwrap();
        scan(&a[off..end], &b[off..end], off as u64, &mut st);
        st.scanned = end as u64;
        off = end;
    }
    let mut st = sh.state.lock().unwrap();
    add_tail(&mut st, common as u64, a.len().max(b.len()) as u64);
    Ok(())
}

/// Compare two equal-length slices starting at offset base
fn scan(a: &[u8], b: &[u8], base: u64, st: &mut State) {
    const BLOCK: usize = 64;
    let mut i = 0;
    while i < a.len() {
        let e = (i + BLOCK).min(a.len());
        if a[i..e] != b[i..e] {
            for k in i..e {
                if a[k] != b[k] {
                    push(st, base + k as u64);
                }
            }
        }
        i = e;
    }
}

fn push(st: &mut State, off: u64) {
    st.diff_bytes += 1;
    let full = st.ranges.len() >= MAX_RANGES;
    match st.ranges.last_mut() {
        Some(r) if off <= r.end + GAP || full => r.end = off + 1,
        _ => st.ranges.push(off..off + 1),
    }
}

/// Bytes [common, longer) exist in one file only
fn add_tail(st: &mut State, common: u64, longer: u64) {
    if longer <= common {
        return;
    }
    st.diff_bytes += longer - common;
    match st.ranges.last_mut() {
        Some(r) if common <= r.end + GAP => r.end = longer,
        _ => st.ranges.push(common..longer),
    }
}

/// Index of the first range that ends after off
pub fn range_at(ranges: &[Range<u64>], off: u64) -> usize {
    ranges.partition_point(|r| r.end <= off)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diff(a: &[u8], b: &[u8]) -> State {
        let mut st = State::default();
        let n = a.len().min(b.len());
        scan(&a[..n], &b[..n], 0, &mut st);
        add_tail(&mut st, n as u64, a.len().max(b.len()) as u64);
        st
    }

    #[test]
    fn equal_and_single_byte() {
        let a = vec![7u8; 1000];
        assert!(diff(&a, &a).ranges.is_empty());
        let mut b = a.clone();
        b[500] = 0;
        let st = diff(&a, &b);
        assert_eq!(st.ranges, vec![500..501]);
        assert_eq!(st.diff_bytes, 1);
    }

    #[test]
    fn near_differences_merge_far_ones_split() {
        let a = vec![0u8; 1000];
        let mut b = a.clone();
        b[100] = 1;
        b[110] = 1; // 9 equal bytes between: merged
        b[300] = 1; // far: new range
        let st = diff(&a, &b);
        assert_eq!(st.ranges, vec![100..111, 300..301]);
        assert_eq!(st.diff_bytes, 3);
    }

    #[test]
    fn tail_of_longer_file() {
        let a = vec![0u8; 100];
        let mut b = vec![0u8; 150];
        assert_eq!(diff(&a, &b).ranges, vec![100..150]);
        // A difference just before the tail joins it
        b[95] = 1;
        let st = diff(&a, &b);
        assert_eq!(st.ranges, vec![95..150]);
        assert_eq!(st.diff_bytes, 51);
        assert_eq!(diff(&[], &[1, 2, 3]).ranges, vec![0..3]);
    }

    #[test]
    fn chunks_continue_ranges_and_range_at() {
        let a = vec![0u8; 64];
        let b = vec![1u8; 64];
        let mut st = State::default();
        scan(&a[..32], &b[..32], 0, &mut st);
        scan(&a[32..], &b[32..], 32, &mut st);
        assert_eq!(st.ranges, vec![0..64]);
        let r = vec![10..20, 40..50];
        assert_eq!(range_at(&r, 0), 0);
        assert_eq!(range_at(&r, 15), 0);
        assert_eq!(range_at(&r, 20), 1);
        assert_eq!(range_at(&r, 60), 2);
    }

    #[test]
    fn start_compares_files() {
        let dir = std::env::temp_dir().join(format!("bigedit-bindiff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (pa, pb) = (dir.join("a.bin"), dir.join("b.bin"));
        let mut b = vec![5u8; 3 << 20];
        std::fs::write(&pa, &b).unwrap();
        b[2 << 20] = 9;
        b.push(1);
        std::fs::write(&pb, &b).unwrap();
        let d = BinDiff::start(&pa, &pb).unwrap();
        while !d.state().done {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(d.state().ranges, vec![(2 << 20)..(2 << 20) + 1, (3 << 20)..(3 << 20) + 1]);
        assert_eq!(d.state().diff_bytes, 2);
        drop(d);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
