//! Search pattern: exact match uses memmem; case-insensitive matching folds ASCII letters only (A–Z / a–z)
//! by lowercasing the data block by block and running memmem, so speed is stable regardless of letter frequency.
//! Non-ASCII bytes (CJK etc.) are unchanged by lowercasing, so UTF-8 text matches as usual.

use memchr::memmem::{self, Finder};

/// Block size for case-insensitive lowercasing: starts small and doubles,
/// so nearby hits (e.g. find next) do not convert a whole large block
const MIN_BLOCK: usize = 4 << 10;
const MAX_BLOCK: usize = 256 << 10;

#[derive(Clone, Debug)]
pub struct Pattern {
    /// Lowercased when case-insensitive
    bytes: Vec<u8>,
    icase: bool,
    finder: Finder<'static>,
}

impl Pattern {
    /// match_case = false means case-insensitive (same as exact when the pattern has no letters)
    pub fn new(bytes: &[u8], match_case: bool) -> Pattern {
        let icase = !match_case && bytes.iter().any(u8::is_ascii_alphabetic);
        let bytes = if icase { bytes.to_ascii_lowercase() } else { bytes.to_vec() };
        let finder = Finder::new(&bytes).into_owned();
        Pattern { bytes, icase, finder }
    }

    /// Exact match (hex search, tests)
    pub fn exact(bytes: &[u8]) -> Pattern {
        Pattern::new(bytes, true)
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// First match in hay
    pub fn find(&self, hay: &[u8]) -> Option<usize> {
        if !self.icase {
            return self.finder.find(hay);
        }
        let mut r = None;
        self.blocks(hay, |low, base| {
            r = self.finder.find(low).map(|p| base + p);
            r.is_some()
        });
        r
    }

    /// Last match in hay (overlap allowed, e.g. "aa" in "aaa" returns 1)
    pub fn find_last(&self, hay: &[u8]) -> Option<usize> {
        let last_in = |d: &[u8]| {
            let mut last = None;
            let mut i = 0;
            while let Some(p) = self.finder.find(&d[i..]) {
                last = Some(i + p);
                i += p + 1;
            }
            last
        };
        if !self.icase {
            return last_in(hay);
        }
        // Blocks overlap, so a match may be found twice; take the maximum
        let mut r = None;
        self.blocks(hay, |low, base| {
            if let Some(p) = last_in(low) {
                r = Some(base + p);
            }
            false
        });
        r
    }

    /// All non-overlapping matches in hay (for highlighting, like Notepad++)
    pub fn find_iter(&self, hay: &[u8]) -> Vec<usize> {
        if self.bytes.is_empty() {
            return Vec::new();
        }
        if self.icase {
            memmem::find_iter(&hay.to_ascii_lowercase(), &self.bytes).collect()
        } else {
            self.finder.find_iter(hay).collect()
        }
    }

    /// Lowercase hay block by block and call f(lower block, block start); stop when f returns true.
    /// Adjacent blocks overlap by len-1 bytes so matches across blocks are not missed;
    /// a match starting in [base, base+block) lies entirely within that block.
    fn blocks(&self, hay: &[u8], mut f: impl FnMut(&[u8], usize) -> bool) {
        let keep = self.bytes.len().saturating_sub(1);
        let mut buf = Vec::with_capacity(MIN_BLOCK + keep);
        let (mut base, mut block) = (0, MIN_BLOCK);
        while base < hay.len() {
            let end = (base + block + keep).min(hay.len());
            buf.clear();
            buf.extend(hay[base..end].iter().map(u8::to_ascii_lowercase));
            if f(&buf, base) || end == hay.len() {
                return;
            }
            base += block;
            block = (block * 2).min(MAX_BLOCK);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Brute force: all (overlapping) case-insensitive matches
    fn model(hay: &[u8], n: &[u8]) -> Vec<usize> {
        (0..hay.len()).filter(|&i| hay.len() - i >= n.len() && hay[i..i + n.len()].eq_ignore_ascii_case(n)).collect()
    }

    #[test]
    fn ignore_case_matches_model_across_blocks() {
        // Lengths span several blocks; matches fall near block boundaries
        let mut hay = Vec::new();
        let mut s = 7u64;
        while hay.len() < MIN_BLOCK * 20 {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            hay.extend_from_slice(match s % 5 {
                0 => &b"NeEdLe"[..],
                1 => "中文".as_bytes(),
                2 => b"needle",
                3 => b"NEE",
                _ => b"x",
            });
        }
        for n in [&b"needle"[..], b"NEEDLE", b"e", b"eN", "中文N".as_bytes()] {
            let p = Pattern::new(n, false);
            let all = model(&hay, n);
            assert_eq!(p.find(&hay), all.first().copied(), "{n:?}");
            assert_eq!(p.find_last(&hay), all.last().copied(), "{n:?}");
            for from in [1, MIN_BLOCK - 3, MIN_BLOCK * 3 + 1] {
                assert_eq!(p.find(&hay[from..]), all.iter().find(|&&i| i >= from).map(|i| i - from));
            }
        }
    }

    #[test]
    fn match_case_and_non_letters() {
        let p = Pattern::new(b"Key", true);
        assert_eq!(p.find(b"key KEY Key"), Some(8));
        let p = Pattern::new(b"Key", false);
        assert_eq!(p.find(b"xx kEY"), Some(3));
        assert_eq!(p.find_iter(b"KEY key"), vec![0, 4]);
        // Non-ASCII unaffected: CJK and Latin-1 bytes match as-is
        let p = Pattern::new("中文".as_bytes(), false);
        assert!(!p.icase);
        assert_eq!(p.find("測試中文".as_bytes()), Some(6));
        let p = Pattern::new(b"\xC4a", false);
        assert_eq!(p.find(b"\xE4A \xC4A"), Some(3));
        // non-overlapping
        assert_eq!(Pattern::new(b"aA", false).find_iter(b"AAAA"), vec![0, 2]);
        assert_eq!(Pattern::new(b"aA", false).find_last(b"AAAA"), Some(2));
    }
}
